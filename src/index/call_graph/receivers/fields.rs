//! The class of a field, such as `self.db` or `this.repo`, and of what has a
//! written type (0847).
//!
//! The walks of the parent module hand each node to this one, which notes what
//! says the class of a field and of a typed name. What a field holds is decided
//! only when a call asks for it, once.

use super::*;

/// What one place says of the class of a field.
#[derive(Debug, Clone, Copy)]
pub(super) enum Says<'c> {
    /// `Kit()` or `new Kit()`, looked up where the object is made.
    Made(&'c str, usize),
    /// A written type, looked up where it is written.
    Written(&'c str, usize),
    /// `self.db = db`: the name `db` where the assignment stands.
    Taken(&'c str, usize),
    /// `None`, `null` or `undefined`, or a field without a value.
    Nothing,
    Unsure,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Place<'c> {
    says: Says<'c>,
    /// The declaration of a field of a script with its type, which decides
    /// alone.
    declared: bool,
    /// A class body of Python binds the name here.
    in_body: bool,
}

/// Whose field a place of a file speaks of, before the scopes are known.
#[derive(Debug, Clone, Copy)]
enum Of<'c> {
    /// The class that is declared at this byte.
    Class(usize),
    /// `name.field` of Python in the scope `scope` at `at`.
    Object {
        scope: usize,
        name: &'c str,
        at: usize,
    },
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Raw<'c> {
    of: Of<'c>,
    field: &'c str,
    place: Place<'c>,
}

/// The object of a call of a script whose name the callee does not keep, such
/// as `this.repo.save()` or `client!.get()`.
#[derive(Debug, Clone, Copy)]
pub(super) enum Receiver<'c> {
    Name(&'c str),
    /// `this` of the class that is declared at the byte (0907).
    Own(usize),
    /// A field of the class that is declared at the byte `class`.
    Field {
        class: usize,
        name: &'c str,
    },
    /// Fields behind a name or behind `this`, as `ctx.location.run()` (0912).
    Path {
        root: Root<'c>,
        path: Chain<'c>,
    },
}

/// A class of Python.
#[derive(Debug, Clone, Copy)]
pub(super) struct ClassBody<'c> {
    scope: usize,
    name: &'c str,
}

/// The first parameter of a method of Python.
#[derive(Debug, Clone, Copy)]
pub(super) struct Method<'c> {
    name: &'c str,
    /// A `classmethod`, whose first parameter is the class.
    of_class: bool,
}

/// What a file declares that only a written type means.
#[derive(Default)]
pub(super) struct TypeNames<'c> {
    /// Type parameters and local types, by name: where in the file they are
    /// what the name means.
    hidden: HashMap<&'c str, Vec<(usize, usize)>>,
    /// The interfaces outside any block of a script, by where they start.
    pub(super) interfaces: HashMap<&'c str, usize>,
    /// The aliases of object types there, the same way (0912).
    pub(super) aliases: HashMap<&'c str, usize>,
    /// What `import type` and `{ type Kit }` outside any block give a name, and
    /// where. Only a written type means it.
    imports: HashMap<&'c str, Vec<(ModuleRef, usize)>>,
}

impl<'c> TypeNames<'c> {
    fn hide(&mut self, name: &'c str, range: (usize, usize)) {
        self.hidden.entry(name).or_default().push(range);
    }

    /// Put the ranges in order, each with the furthest end up to it, so that one
    /// look says whether a place is inside any.
    pub(super) fn finish(&mut self) {
        for ranges in self.hidden.values_mut() {
            ranges.sort_unstable();
            let mut end = 0;
            for range in ranges {
                end = end.max(range.1);
                range.1 = end;
            }
        }
    }

    pub(super) fn hides(&self, name: &str, at: usize) -> bool {
        self.hidden.get(name).is_some_and(|ranges| {
            let before = ranges.partition_point(|range| range.0 <= at);
            before > 0 && at < ranges[before - 1].1
        })
    }
}

/// The places of one field, and what they say once a call asked.
#[derive(Default)]
pub(super) struct Field<'c> {
    places: Vec<Place<'c>>,
    decided: OnceCell<Decision<'c>>,
}

/// The one class that a field holds.
#[derive(Debug, Clone)]
pub(super) struct Held<'c> {
    pub(super) class: &'c str,
    /// What [`Scopes::class_at`] says of it.
    pub(super) found: (Option<usize>, Vec<ModuleRef>),
    at: usize,
    /// Some place that decided is a written type.
    typed: bool,
}

#[derive(Debug, Clone)]
pub(super) enum Decision<'c> {
    /// The class binds no such field, or only to `None`.
    Absent,
    Unsure,
    Sure(Held<'c>),
}

/// What `this` is in some code of a script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum This {
    /// No object of a class.
    Other,
    /// Directly in the body of the class that is declared at this byte.
    Body(usize),
    /// An object of that class.
    Instance(usize),
}

fn is_static(member: Node) -> bool {
    let mut cursor = member.walk();
    member
        .children(&mut cursor)
        .any(|child| child.kind() == "static")
}

/// What `this` is in `child` of `node`, where it is `outer` around `node`.
pub(super) fn this_inside(node: Node, child: Node, outer: This) -> This {
    let plain = match outer {
        This::Body(_) => This::Other,
        other => other,
    };
    match node.kind() {
        "class_declaration" | "abstract_class_declaration" | "class" => {
            if child.kind() == "class_body" {
                This::Body(node.start_byte())
            } else {
                plain
            }
        }
        "class_body" => outer,
        // A computed name is run by what is around.
        "method_definition" => match outer {
            _ if node.child_by_field_name("name") == Some(child) => plain,
            This::Body(class) if !is_static(node) => This::Instance(class),
            _ => This::Other,
        },
        "public_field_definition" => match outer {
            This::Body(class)
                if node.child_by_field_name("value") == Some(child) && !is_static(node) =>
            {
                This::Instance(class)
            }
            _ => plain,
        },
        "function_declaration"
        | "function_expression"
        | "generator_function"
        | "generator_function_declaration"
        | "class_static_block"
        | "internal_module"
        | "module" => This::Other,
        _ => plain,
    }
}

pub(super) fn identifier(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with(|c: char| c.is_ascii_digit())
        && word.chars().all(|c| c.is_alphanumeric() || c == '_')
        && word != "None"
}

/// `lib.Kit` or `a.b.Kit`: names with dots between them (0904).
pub(super) fn dotted(name: &str) -> bool {
    name.contains('.') && name.split('.').all(identifier)
}

/// A name, also behind others: `Kit` or `lib.Kit`.
fn qualified(name: &str) -> bool {
    name.split('.').all(identifier)
}

/// A written type of Python without the quotes around it.
fn unquoted(written: &str) -> &str {
    let written = written.trim();
    ['"', '\'']
        .into_iter()
        .find_map(|quote| written.strip_prefix(quote)?.strip_suffix(quote))
        .map_or(written, str::trim)
}

/// The class that a written type of Python names: `Kit`, `Kit | None`,
/// `None | Kit` and `Optional[Kit]`, as a whole or the name in it also as a
/// string, each also with arguments, `Repo[User]` (0898), and with the module in
/// front of it, `lib.Kit` (0904). Nothing for any other form.
pub(crate) fn python_type(written: &str) -> Option<&str> {
    let written = unquoted(written);
    let optional = written.strip_prefix("typing.").unwrap_or(written);
    if let Some(inner) = optional
        .strip_prefix("Optional[")
        .and_then(|rest| rest.strip_suffix(']'))
    {
        return Some(without_arguments(unquoted(inner))).filter(|name| qualified(name));
    }
    let mut parts = written.split('|').map(unquoted);
    let name = match (parts.next(), parts.next(), parts.next()) {
        (Some(one), None, _) => one,
        (Some("None"), Some(other), None) | (Some(other), Some("None"), None) => other,
        _ => return None,
    };
    let name = without_arguments(name);
    qualified(name).then_some(name)
}

/// `Repo` of `Repo[User]`.
fn without_arguments(written: &str) -> &str {
    written
        .strip_suffix(']')
        .and_then(|rest| rest.split_once('['))
        .map_or(written, |(name, _)| name.trim_end())
}

/// The class that a `type_annotation` of a script names: `Kit`, also with
/// arguments, `Repo<User>` (0898), and with `null` and `undefined`. Nothing for any other form.
fn script_type<'c>(annotation: Node, content: &'c str) -> Option<(&'c str, usize)> {
    if annotation.kind() != "type_annotation" {
        return None;
    }
    script_type_of(*parts(annotation).first()?, content)
}

/// The same for the type inside the annotation (0907).
pub(crate) fn script_type_of<'c>(written: Node, content: &'c str) -> Option<(&'c str, usize)> {
    let mut nodes = vec![written];
    let mut found = None;
    while let Some(node) = nodes.pop() {
        match node.kind() {
            _ if matches!(text(node, content), "null" | "undefined") => {}
            "union_type" => nodes.extend(parts(node)),
            "generic_type" => nodes.push(node.child_by_field_name("name")?),
            "type_identifier" if found.is_none() => {
                found = Some((text(node, content), node.start_byte()));
            }
            _ => return None,
        }
    }
    found
}

/// The name of a call of a plain name, `Kit()`, and where it stands.
fn called<'c>(value: Node, content: &'c str) -> Option<(&'c str, usize)> {
    if value.kind() != "call" {
        return None;
    }
    let function = value.child_by_field_name("function")?;
    let name = text(function, content);
    (function.kind() == "identifier" && name != "super").then_some((name, value.start_byte()))
}

/// `lib.Kit` of the call `lib.Kit()`, and where it stands (0904).
fn called_through<'c>(value: Node, content: &'c str) -> Option<(&'c str, usize)> {
    if value.kind() != "call" {
        return None;
    }
    let function = value.child_by_field_name("function")?;
    let name = text(function, content);
    (function.kind() == "attribute" && dotted(name)).then_some((name, value.start_byte()))
}

/// By PEP 8 the name of a function, not of a class.
fn lowercase(name: &str) -> bool {
    name.trim_start_matches('_').starts_with(char::is_lowercase)
}

/// Where an assignment of Python puts its value: that of the last of a chain.
fn assigned_value(node: Node<'_>) -> Option<Node<'_>> {
    let mut value = node.child_by_field_name("right")?;
    while value.kind() == "assignment"
        && let Some(right) = value.child_by_field_name("right")
    {
        value = right;
    }
    Some(value)
}

/// What one assignment of Python says: `value` is `None` for `name: T` alone.
fn python_says<'c>(
    written: Option<Node>,
    value: Option<Node>,
    at: usize,
    content: &'c str,
) -> Says<'c> {
    let construction = value.and_then(|value| called(value, content));
    let through = value.and_then(|value| called_through(value, content));
    if let Some(written) = written {
        // A construction decides, as for a variable.
        return match construction {
            Some((class, made_at)) if !lowercase(class) => Says::Made(class, made_at),
            // The type also stays before `lib.Kit()`, as a module from outside
            // the project, such as `threading.Lock()`, says nothing.
            _ => match (python_type(text(written, content)), through) {
                (Some(class), _) => Says::Written(class, written.start_byte()),
                (None, Some((class, made_at)))
                    if !class.rsplit('.').next().is_some_and(lowercase) =>
                {
                    Says::Made(class, made_at)
                }
                (None, _) => Says::Unsure,
            },
        };
    }
    match (construction.or(through), value) {
        (Some((class, made_at)), _) => Says::Made(class, made_at),
        (None, Some(value)) if value.kind() == "none" => Says::Nothing,
        (None, Some(value)) if value.kind() == "identifier" => {
            Says::Taken(text(value, content), at)
        }
        _ => Says::Unsure,
    }
}

/// The names of `import type Kit from ..` and `import type { Kit } from ..` in
/// the block `scope`.
pub(super) fn type_statement(walk: &mut Walk<'_>, node: Node, scope: usize) {
    let content = walk.content;
    let at = node.start_byte();
    let source = node
        .child_by_field_name("source")
        .and_then(|source| string_of(source, content));
    let Some(module) = source else {
        return;
    };
    for clause in parts(node) {
        if clause.kind() != "import_clause" {
            continue;
        }
        for part in parts(clause) {
            match part.kind() {
                "identifier" => {
                    let name = text(part, content);
                    type_import(walk, scope, name, (module, "default"), at);
                }
                "named_imports" => {
                    for specifier in parts(part) {
                        if let Some(name) = specifier.child_by_field_name("name") {
                            let bound = specifier.child_by_field_name("alias").unwrap_or(name);
                            let of = (module, text(name, content));
                            type_import(walk, scope, text(bound, content), of, at);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// `name` is the member `of.1` of the module `of.0` as a type only. In a block
/// it is not followed and hides the name.
pub(super) fn type_import<'c>(
    walk: &mut Walk<'c>,
    scope: usize,
    name: &'c str,
    of: (&str, &str),
    at: usize,
) {
    if scope != 0 {
        let range = (walk.scopes[scope].start, walk.scopes[scope].end);
        walk.objects.types.hide(name, range);
        return;
    }
    let of = ModuleRef {
        module: of.0.to_string(),
        member: Some(of.1.to_string()),
    };
    walk.objects
        .types
        .imports
        .entry(name)
        .or_default()
        .push((of, at));
}

/// The class `name` of Python and its type parameters.
pub(super) fn python_class(walk: &mut Walk<'_>, node: Node, scope: usize) {
    let content = walk.content;
    if let Some(name) = node.child_by_field_name("name") {
        let body = ClassBody {
            scope,
            name: text(name, content),
        };
        walk.objects.classes.insert(node.start_byte(), body);
    }
    python_type_parameters(walk, node);
}

fn python_type_parameters(walk: &mut Walk<'_>, node: Node) {
    let Some(list) = node.child_by_field_name("type_parameters") else {
        return;
    };
    // The name comes first; a bound or a default after it hides nothing.
    for parameter in parts(list) {
        let mut name = Some(parameter);
        while let Some(part) = name.filter(|part| part.kind() != "identifier") {
            name = parts(part).first().copied();
        }
        if let Some(name) = name {
            let range = (node.start_byte(), node.end_byte());
            walk.objects.types.hide(text(name, walk.content), range);
        }
    }
}

/// The first parameter and the typed parameters of the function `node` of
/// Python, whose scope is `inside` in the scope `around`.
pub(super) fn python_function(walk: &mut Walk<'_>, node: Node, around: usize, inside: usize) {
    let content = walk.content;
    python_type_parameters(walk, node);
    let Some(parameters) = node.child_by_field_name("parameters") else {
        return;
    };
    let body = node
        .child_by_field_name("body")
        .map_or_else(|| node.start_byte(), |body| body.start_byte());
    let method = node.kind() == "function_definition" && walk.scopes[around].kind == Kind::Class;
    if method {
        walk.scopes[inside].method = python_method(walk, node, parameters);
    }
    for parameter in parts(parameters) {
        let name = match parameter.kind() {
            "typed_parameter" => parameter.named_child(0),
            "typed_default_parameter" => parameter.child_by_field_name("name"),
            _ => None,
        };
        let Some(name) = name.filter(|name| name.kind() == "identifier") else {
            continue;
        };
        let Some(written) = parameter.child_by_field_name("type") else {
            continue;
        };
        if let Some(class) = python_type(text(written, content)) {
            let typed = Construction {
                class,
                at: node.start_byte(),
                made_at: written.start_byte(),
                after: body,
                source: Source::Parameter,
                or_type: None,
                call: None,
                path: Chain::default(),
            };
            walk.objects.keep(inside, text(name, content), typed);
        }
    }
}

/// Note a `staticmethod` or `classmethod`, before its `def` is read.
pub(super) fn python_decorated(walk: &mut Walk<'_>, node: Node) {
    let content = walk.content;
    let Some(definition) = node.child_by_field_name("definition") else {
        return;
    };
    for decorator in parts(node) {
        if decorator.kind() != "decorator" {
            continue;
        }
        let used = text(decorator, content).trim_end();
        let at = definition.start_byte();
        if used.ends_with("staticmethod") {
            walk.unbound.insert(at, true);
        } else if used.ends_with("classmethod") {
            walk.unbound.entry(at).or_insert(false);
        }
    }
}

/// The first parameter of a method, `None` for a `staticmethod`.
fn python_method<'c>(walk: &Walk<'c>, node: Node, parameters: Node) -> Option<Method<'c>> {
    let content = walk.content;
    let first = parameters.named_child(0)?;
    let name = match first.kind() {
        "identifier" => first,
        "typed_parameter" => first.named_child(0)?,
        "default_parameter" | "typed_default_parameter" => first.child_by_field_name("name")?,
        _ => return None,
    };
    if name.kind() != "identifier" {
        return None;
    }
    let called = node
        .child_by_field_name("name")
        .map(|name| text(name, content));
    // These are static or of the class without a word that says so.
    let mut of_class = matches!(
        called,
        Some("__new__" | "__init_subclass__" | "__class_getitem__")
    );
    match walk.unbound.get(&node.start_byte()) {
        Some(true) => return None,
        Some(false) => of_class = true,
        None => {}
    }
    Some(Method {
        name: text(name, content),
        of_class,
    })
}

/// The `name.field` or class body name that an assignment of Python gives a
/// value, and the typed variable of it.
pub(super) fn python_assignment(walk: &mut Walk<'_>, node: Node, scope: usize) {
    let content = walk.content;
    let Some(left) = node.child_by_field_name("left") else {
        return;
    };
    let at = node.start_byte();
    let written = node.child_by_field_name("type");
    let value = assigned_value(node);
    if !matches!(left.kind(), "identifier" | "attribute") {
        python_unsure(walk, left, scope);
        return;
    }
    let place = Place {
        says: python_says(written, value, at, content),
        declared: false,
        in_body: false,
    };
    if left.kind() == "attribute" {
        python_attribute(walk, left, scope, place);
        return;
    }
    let name = text(left, content);
    if walk.scopes[scope].kind == Kind::Class {
        walk.raw.push(Raw {
            of: Of::Class(walk.scopes[scope].start),
            field: name,
            place: Place {
                in_body: value.is_some(),
                ..place
            },
        });
        return;
    }
    // `kit: Kit = make()`.
    let (Some(written), Some(value)) = (written, value) else {
        return;
    };
    let Some(class) = python_type(text(written, content)) else {
        return;
    };
    if node.child_by_field_name("right") != Some(value) {
        return;
    }
    match called(value, content) {
        // A function by its name: the type says it when the call is of no class.
        Some((function, _)) if lowercase(function) => {
            if let Some(made) = walk.objects.kept(scope, name, at) {
                made.or_type = Some((class, written.start_byte()));
            }
        }
        Some(_) => {}
        None => {
            // `kit: Kit = client.create()` keeps its call for after the type.
            let call = walk
                .objects
                .kept(scope, name, at)
                .and_then(|held| held.call);
            let typed = Construction {
                class,
                at,
                made_at: written.start_byte(),
                after: 0,
                source: Source::Typed,
                or_type: None,
                call,
                path: Chain::default(),
            };
            walk.objects.keep(scope, name, typed);
        }
    }
}

/// Note `place` for `name.field`, and `self.field.method = ..`.
fn python_attribute<'c>(walk: &mut Walk<'c>, target: Node, scope: usize, place: Place<'c>) {
    let content = walk.content;
    let (Some(object), Some(attribute)) = (
        target.child_by_field_name("object"),
        target.child_by_field_name("attribute"),
    ) else {
        return;
    };
    let attribute = text(attribute, content);
    if object.kind() == "identifier" {
        let of = Of::Object {
            scope,
            name: text(object, content),
            at: target.start_byte(),
        };
        walk.raw.push(Raw {
            of,
            field: attribute,
            place,
        });
    } else if object.kind() == "attribute"
        && let Some(field) = object.child_by_field_name("attribute")
    {
        walk.objects
            .replaced
            .insert((text(field, content), attribute));
    }
}

/// A target of Python that gives a field a value that says nothing: a loop, a
/// tuple, `with .. as`, `del` and the like.
pub(super) fn python_unsure(walk: &mut Walk<'_>, target: Node, scope: usize) {
    let mut nodes = vec![target];
    while let Some(node) = nodes.pop() {
        if node.child_by_field_name("attribute").is_some() {
            let place = Place {
                says: Says::Unsure,
                declared: false,
                in_body: false,
            };
            python_attribute(walk, node, scope, place);
        } else if !matches!(node.kind(), "identifier" | "subscript") {
            nodes.extend(parts(node));
        }
    }
}

/// The typed parameters of a function of a script, whose scope is `inside`.
pub(super) fn script_parameters(walk: &mut Walk<'_>, node: Node, inside: usize) {
    let content = walk.content;
    let Some(parameters) = node.child_by_field_name("parameters") else {
        return;
    };
    for parameter in parts(parameters) {
        let (Some(name), Some(written)) = (
            parameter.child_by_field_name("pattern"),
            parameter.child_by_field_name("type"),
        ) else {
            continue;
        };
        let typed = Construction {
            class: "",
            at: node.start_byte(),
            made_at: 0,
            // The default of a later parameter sees it.
            after: parameter.end_byte(),
            source: Source::Parameter,
            or_type: None,
            call: None,
            path: Chain::default(),
        };
        if name.kind() == "object_pattern" {
            destructured(walk, inside, name, written, typed);
        } else if name.kind() == "identifier"
            && let Some((class, made_at)) = script_type(written, content)
        {
            let typed = Construction {
                class,
                made_at,
                ..typed
            };
            walk.objects.keep(inside, text(name, content), typed);
        }
    }
}

/// The object type that `written` is, also with `null` and `undefined`.
pub(crate) fn object_type_of<'t>(written: Node<'t>, content: &str) -> Option<Node<'t>> {
    let mut nodes = vec![written];
    let mut found = None;
    while let Some(node) = nodes.pop() {
        match node.kind() {
            _ if matches!(text(node, content), "null" | "undefined") => {}
            "union_type" => nodes.extend(parts(node)),
            "object_type" if found.is_none() => found = Some(node),
            _ => return None,
        }
    }
    found
}

/// The names that the object pattern `pattern` binds, each with the fields that
/// it is taken from (0912). A name with a default and `...rest` say nothing.
fn pattern_paths<'c>(pattern: Node, content: &'c str) -> Vec<(Chain<'c>, &'c str)> {
    let mut found = Vec::new();
    let mut nodes = vec![(pattern, Chain::default())];
    while let Some((node, path)) = nodes.pop() {
        for part in parts(node) {
            match part.kind() {
                "shorthand_property_identifier_pattern" => {
                    let name = text(part, content);
                    found.extend(path.then(&[name]).map(|path| (path, name)));
                }
                "pair_pattern" => {
                    let (Some(key), Some(value)) = (
                        part.child_by_field_name("key"),
                        part.child_by_field_name("value"),
                    ) else {
                        continue;
                    };
                    if !matches!(
                        key.kind(),
                        "property_identifier" | "private_property_identifier"
                    ) {
                        continue;
                    }
                    let Some(path) = path.then(&[text(key, content)]) else {
                        continue;
                    };
                    match value.kind() {
                        "identifier" => found.push((path, text(value, content))),
                        "object_pattern" => nodes.push((value, path)),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
    found
}

/// Keep what `pattern` with the type annotation `written` binds (0912). A type
/// written in place says the class there; a named one is asked when the links
/// are made.
fn destructured<'c>(
    walk: &mut Walk<'c>,
    scope: usize,
    pattern: Node,
    written: Node,
    typed: Construction<'c>,
) {
    let content = walk.content;
    if written.kind() != "type_annotation" {
        return;
    }
    let Some(written) = parts(written).first().copied() else {
        return;
    };
    for (path, name) in pattern_paths(pattern, content) {
        // Into the object types that are written in place.
        let mut at = written;
        let mut taken = 0;
        while taken < path.len
            && let Some(body) = object_type_of(at, content)
            && let Some(next) = property_type(body, path.names[taken], content)
        {
            at = next;
            taken += 1;
        }
        let Some((class, made_at)) = script_type_of(at, content) else {
            continue;
        };
        let Some(rest) = Chain::default().then(&path.names()[taken..]) else {
            continue;
        };
        let held = Construction {
            class,
            made_at,
            path: rest,
            ..typed
        };
        walk.objects.keep(scope, name, held);
    }
}

/// The type of the one property `name` of the object type `body`.
fn property_type<'t>(body: Node<'t>, name: &str, content: &str) -> Option<Node<'t>> {
    let mut named = parts(body).into_iter().filter(|member| {
        member
            .child_by_field_name("name")
            .is_some_and(|of| text(of, content) == name)
    });
    let (member, None) = (named.next()?, named.next()) else {
        return None;
    };
    if member.kind() != "property_signature" {
        return None;
    }
    let annotation = member.child_by_field_name("type")?;
    parts(annotation).first().copied()
}

/// The name or `this` that `value` reads fields of, and the fields, as
/// `ctx.nested.location`, also with `!` and `?.` (0912).
fn fields_of<'c>(mut value: Node, this: This, content: &'c str) -> Option<(Root<'c>, Chain<'c>)> {
    let mut names = Vec::new();
    loop {
        match value.kind() {
            "non_null_expression" | "parenthesized_expression" => {
                value = *parts(value).first()?;
            }
            "member_expression" if names.len() < MAX_STEPS => {
                names.push(text(value.child_by_field_name("property")?, content));
                value = value.child_by_field_name("object")?;
            }
            _ => break,
        }
    }
    names.reverse();
    let path = Chain::default().then(&names)?;
    let root = match (value.kind(), this) {
        ("identifier", _) => Root::Name(text(value, content)),
        ("this", This::Instance(class)) => Root::Own(class),
        _ => return None,
    };
    Some((root, path))
}

/// `const l = ctx.location` and `const { location } = ctx` without a written
/// type: what the name holds is what the fields hold (0912). With one, the
/// pattern is read by it.
pub(super) fn script_member_value(walk: &mut Walk<'_>, declarator: Node, scope: usize, this: This) {
    let content = walk.content;
    let Some(name) = declarator.child_by_field_name("name") else {
        return;
    };
    let typed = Construction {
        class: "",
        at: declarator.start_byte(),
        made_at: 0,
        after: 0,
        source: Source::Typed,
        or_type: None,
        call: None,
        path: Chain::default(),
    };
    if let Some(written) = declarator.child_by_field_name("type") {
        if name.kind() == "object_pattern" {
            destructured(walk, scope, name, written, typed);
        }
        return;
    }
    let Some(value) = declarator.child_by_field_name("value") else {
        return;
    };
    let Some((root, path)) = fields_of(value, this, content) else {
        return;
    };
    let names = match name.kind() {
        "object_pattern" => pattern_paths(name, content),
        // `const a = b` is not followed.
        "identifier" if path.len > 0 => vec![(Chain::default(), text(name, content))],
        _ => return,
    };
    let (class, own) = match root {
        Root::Name(name) => (name, None),
        Root::Own(class) => ("this", Some(class)),
    };
    for (more, name) in names {
        let Some(path) = path.then(more.names()) else {
            continue;
        };
        let held = Construction {
            class,
            made_at: value.start_byte(),
            source: Source::Member(own),
            path,
            ..typed
        };
        walk.objects.keep(scope, name, held);
    }
}

/// `const kit: Kit = make()` and `let kit: Kit;` (0907). A construction says the
/// class itself, so its written type counts only once the name is assigned again.
pub(super) fn script_variable(walk: &mut Walk<'_>, declarator: Node, scope: usize) {
    let content = walk.content;
    let (Some(name), Some(written)) = (
        declarator.child_by_field_name("name"),
        declarator.child_by_field_name("type"),
    ) else {
        return;
    };
    if name.kind() != "identifier" {
        return;
    }
    let made = declarator
        .child_by_field_name("value")
        .and_then(|value| new_of(value, content));
    if let Some((class, made_at)) = script_type(written, content) {
        if made.is_some() {
            let key = (scope, declarator.start_byte());
            walk.objects.written.insert(key, (class, made_at));
            return;
        }
        let typed = Construction {
            class,
            at: declarator.start_byte(),
            made_at,
            after: 0,
            source: Source::Typed,
            or_type: None,
            call: None,
            path: Chain::default(),
        };
        walk.objects.keep(scope, text(name, content), typed);
    }
}

/// Note what `node` of a script says of types and fields, where `this` is `this`.
pub(super) fn script_node(walk: &mut Walk<'_>, node: Node, this: This, block: usize) {
    let content = walk.content;
    if let Some(parameters) = node.child_by_field_name("type_parameters") {
        for parameter in parts(parameters) {
            if let Some(name) = parameter.child_by_field_name("name") {
                let range = (node.start_byte(), node.end_byte());
                walk.objects.types.hide(text(name, content), range);
            }
        }
    }
    match node.kind() {
        "class_declaration" | "abstract_class_declaration" => {
            if let Some(name) = node.child_by_field_name("name") {
                let name = text(name, content);
                walk.objects.script_names.insert(node.start_byte(), name);
            }
        }
        "interface_declaration" | "type_alias_declaration" => {
            script_local_type(walk, node, block);
        }
        "public_field_definition" => {
            if let This::Body(class) = this
                && !is_static(node)
            {
                script_field(walk, node, class);
            }
        }
        "method_definition" => {
            if let This::Body(class) = this
                && !is_static(node)
            {
                script_member(walk, node, class);
            }
        }
        "assignment_expression" => {
            if let Some(left) = node.child_by_field_name("left") {
                let value = node.child_by_field_name("right");
                script_targets(walk, left, value, this);
            }
        }
        "augmented_assignment_expression" | "for_in_statement" => {
            // `for (const x of ..)` declares a name of its own.
            if node.child_by_field_name("kind").is_none()
                && let Some(left) = node.child_by_field_name("left")
            {
                script_targets(walk, left, None, this);
            }
        }
        "update_expression" => {
            if let Some(argument) = node.child_by_field_name("argument") {
                script_targets(walk, argument, None, this);
            }
        }
        "unary_expression" => {
            let delete = node
                .child_by_field_name("operator")
                .is_some_and(|operator| text(operator, content) == "delete");
            if delete && let Some(argument) = node.child_by_field_name("argument") {
                script_targets(walk, argument, None, this);
            }
        }
        "call_expression" => script_receiver(walk, node, this),
        _ => {}
    }
}

/// An interface of the file, or a name that a local type hides.
fn script_local_type(walk: &mut Walk<'_>, node: Node, block: usize) {
    let content = walk.content;
    let Some(name) = node.child_by_field_name("name") else {
        return;
    };
    let name = text(name, content);
    if block != 0 {
        let around = &walk.scopes[block];
        let range = (around.start, around.end);
        walk.objects.types.hide(name, range);
    } else if node.kind() == "interface_declaration" {
        walk.objects
            .types
            .interfaces
            .entry(name)
            .or_insert_with(|| node.start_byte());
    } else if node
        .child_by_field_name("value")
        .and_then(|value| object_type_of(value, content))
        .is_some()
    {
        walk.objects
            .types
            .aliases
            .entry(name)
            .or_insert_with(|| node.start_byte());
    }
}

fn script_place<'c>(walk: &mut Walk<'c>, class: usize, field: &'c str, says: Says<'c>) {
    let place = Place {
        says,
        declared: false,
        in_body: false,
    };
    walk.raw.push(Raw {
        of: Of::Class(class),
        field,
        place,
    });
}

/// What the value of a field says.
fn script_says<'c>(value: Node, at: usize, content: &'c str) -> Says<'c> {
    if let Some((class, made_at)) = new_of(value, content) {
        return Says::Made(class, made_at);
    }
    match text(value, content) {
        "null" | "undefined" => Says::Nothing,
        word if value.kind() == "identifier" => Says::Taken(word, at),
        _ => Says::Unsure,
    }
}

/// `repo: Repo` or `repo = new Repo()` in a class body.
fn script_field(walk: &mut Walk<'_>, node: Node, class: usize) {
    let content = walk.content;
    let Some(name) = node.child_by_field_name("name") else {
        return;
    };
    let field = text(name, content);
    if let Some(written) = node.child_by_field_name("type") {
        let says = match script_type(written, content) {
            Some((class, at)) => Says::Written(class, at),
            None => Says::Unsure,
        };
        walk.raw.push(Raw {
            of: Of::Class(class),
            field,
            place: Place {
                says,
                declared: true,
                in_body: false,
            },
        });
        return;
    }
    let says = match node.child_by_field_name("value") {
        // A name of the file, not a parameter of the constructor.
        Some(value) => match script_says(value, node.start_byte(), content) {
            Says::Taken(..) => Says::Unsure,
            says => says,
        },
        None => Says::Nothing,
    };
    script_place(walk, class, field, says);
}

/// A method or accessor takes the name, and `constructor(private repo: Repo)`
/// declares fields.
fn script_member(walk: &mut Walk<'_>, node: Node, class: usize) {
    let content = walk.content;
    let Some(name) = node.child_by_field_name("name") else {
        return;
    };
    let name = text(name, content);
    if name != "constructor" {
        walk.raw.push(Raw {
            of: Of::Class(class),
            field: name,
            place: Place {
                says: Says::Unsure,
                declared: true,
                in_body: false,
            },
        });
        return;
    }
    let Some(parameters) = node.child_by_field_name("parameters") else {
        return;
    };
    for parameter in parts(parameters) {
        let mut cursor = parameter.walk();
        let property = parameter
            .children(&mut cursor)
            .any(|part| matches!(part.kind(), "accessibility_modifier" | "readonly"));
        let Some(pattern) = parameter.child_by_field_name("pattern") else {
            continue;
        };
        if !property || pattern.kind() != "identifier" {
            continue;
        }
        let written = parameter.child_by_field_name("type");
        let says = match written.and_then(|written| script_type(written, content)) {
            Some((class, at)) => Says::Written(class, at),
            None => Says::Unsure,
        };
        walk.raw.push(Raw {
            of: Of::Class(class),
            field: text(pattern, content),
            place: Place {
                says,
                declared: written.is_some(),
                in_body: false,
            },
        });
    }
}

/// The name of the field that `node` is of `this`: `this.name`, `this.#name` or
/// `this['name']`.
fn field_of_this<'c>(node: Node, content: &'c str) -> Option<&'c str> {
    let name = match node.kind() {
        "member_expression" => text(node.child_by_field_name("property")?, content),
        "subscript_expression" => string_of(node.child_by_field_name("index")?, content)?,
        _ => return None,
    };
    (unwrapped(node.child_by_field_name("object")?).kind() == "this").then_some(name)
}

/// The fields of `this` that an assignment gives a value, `value` when the
/// target is the field alone, and `this.field.method = ..`.
fn script_targets(walk: &mut Walk<'_>, target: Node, value: Option<Node>, this: This) {
    let content = walk.content;
    // With each target, whether the value is its own.
    let mut nodes = vec![(target, true)];
    while let Some((node, alone)) = nodes.pop() {
        let node = unwrapped(node);
        match node.kind() {
            "member_expression" | "subscript_expression" => {
                if let Some(field) = field_of_this(node, content) {
                    if let This::Instance(class) = this {
                        let says = value.filter(|_| alone).map_or(Says::Unsure, |value| {
                            script_says(value, node.start_byte(), content)
                        });
                        script_place(walk, class, field, says);
                    }
                } else if let Some(property) = node.child_by_field_name("property")
                    && let Some(object) = node.child_by_field_name("object")
                    && let Some(field) = field_of_this(unwrapped(object), content)
                {
                    walk.objects
                        .replaced
                        .insert((field, text(property, content)));
                }
            }
            "object_pattern" | "array_pattern" | "rest_pattern" => {
                nodes.extend(parts(node).into_iter().map(|part| (part, false)));
            }
            "pair_pattern" => {
                nodes.extend(node.child_by_field_name("value").map(|part| (part, false)));
            }
            "assignment_pattern" | "object_assignment_pattern" => {
                nodes.extend(node.child_by_field_name("left").map(|part| (part, false)));
            }
            _ => {}
        }
    }
}

/// Note the object of `this.repo.save()` and of `client!.get()`, whose callee
/// does not keep it.
fn script_receiver(walk: &mut Walk<'_>, call: Node, this: This) {
    let content = walk.content;
    let Some(callee) = call.child_by_field_name("function") else {
        return;
    };
    if callee.kind() != "member_expression" {
        return;
    }
    let Some(mut object) = callee.child_by_field_name("object") else {
        return;
    };
    let mut asserted = false;
    while object.kind() == "non_null_expression"
        && let Some(inner) = parts(object).first().copied()
    {
        object = inner;
        asserted = true;
    }
    let receiver = match (object.kind(), this) {
        ("identifier", _) if asserted => Receiver::Name(text(object, content)),
        ("this", This::Instance(class)) => Receiver::Own(class),
        ("member_expression" | "parenthesized_expression", _) => {
            match fields_of(object, this, content) {
                // `this.repo` has rules of its own.
                Some((Root::Own(class), path)) if path.len == 1 => Receiver::Field {
                    class,
                    name: path.names[0],
                },
                Some((root, path)) if path.len > 0 => Receiver::Path { root, path },
                _ => return,
            }
        }
        _ => return,
    };
    walk.objects
        .receivers
        .insert((call.start_byte(), call.end_byte()), receiver);
}

/// Give each field place to its class, once all names of the scopes are known.
pub(super) fn attribute<'c>(scopes: &mut Scopes<'c>, raw: Vec<Raw<'c>>) {
    for Raw {
        of,
        field,
        mut place,
    } in raw
    {
        let class = match of {
            Of::Class(class) => class,
            Of::Object { scope, name, at } => {
                let Some((class, of_class)) = scopes.object_of(scope, name, at) else {
                    continue;
                };
                // `cls.db = ..` sets what the objects see without their own.
                if of_class {
                    place.says = Says::Unsure;
                }
                scopes.scopes[class].start
            }
        };
        scopes
            .objects
            .fields
            .entry((class, field))
            .or_default()
            .places
            .push(place);
    }
}

impl<'c> Scopes<'c> {
    /// The class scope whose object `name` is in the code at `at` of `scope`,
    /// and whether `name` is the class itself. `None` when `name` is not the
    /// first parameter of a method around, or something binds it again.
    fn object_of(&self, scope: usize, name: &str, at: usize) -> Option<(usize, bool)> {
        let mut open = Some(scope);
        while let Some(i) = open {
            let scope = &self.scopes[i];
            if matches!(scope.kind, Kind::Class | Kind::Module) {
                return None;
            }
            // What stands before the body runs around the function.
            if at >= scope.body {
                if let Some(method) = scope.method.filter(|method| method.name == name) {
                    let bound = scope.names.get(name)?;
                    let sure = bound.places.len() == 1 && !self.objects.dropped.contains(name);
                    let class = scope.parent?;
                    return sure.then_some((class, method.of_class));
                }
                if scope.names.contains_key(name) {
                    return None;
                }
            }
            open = scope.parent;
        }
        None
    }

    /// What a type only import gives `name` at `at`, when no scope binds the
    /// name in any other way.
    fn imported_type(&self, name: &str, at: usize) -> Option<ModuleRef> {
        let [(of, imported_at)] = self.objects.types.imports.get(name)?.as_slice() else {
            return None;
        };
        let mut open = self.innermost(at);
        while let Some(i) = open {
            if let Some(bound) = self.scopes[i].names.get(name) {
                // `import { type Kit }` binds the name itself.
                let itself = i == 0
                    && bound.modules.is_empty()
                    && matches!(bound.places.as_slice(), [(place, _)] if place == imported_at);
                if !itself {
                    return None;
                }
            }
            open = self.scopes[i].parent;
        }
        Some(of.clone())
    }

    /// The class that the written type `name` at `at` means, as
    /// [`Self::class_at`] says it; also an interface of a script file.
    pub(super) fn type_at(&self, name: &str, at: usize) -> Option<(Option<usize>, Vec<ModuleRef>)> {
        if self.objects.types.hides(name, at) {
            return None;
        }
        if let Some(of) = self.imported_type(name, at) {
            return Some((None, vec![of]));
        }
        if let Some(found) = self.class_at(name, at) {
            return Some(found);
        }
        let start = *self.objects.types.interfaces.get(name)?;
        let mut open = self.innermost(at);
        while let Some(i) = open {
            if self.scopes[i].names.contains_key(name) {
                return None;
            }
            open = self.scopes[i].parent;
        }
        Some((Some(start), Vec::new()))
    }
}

impl<'c> Receivers<'c> {
    /// The call of `method` on the object of a class that a written type names.
    pub(super) fn on_type(
        &self,
        scopes: &Scopes<'c>,
        class: &str,
        at: usize,
        method: &str,
    ) -> Option<Made> {
        let found = scopes.type_at(class, at)?;
        let mut made = self.method_on(scopes, class, found, at, method)?;
        made.typed = true;
        Some(made)
    }

    /// The call of `method` on the field `field` of the class that is declared
    /// at the byte `class`.
    pub(super) fn on_field(
        &self,
        scopes: &Scopes<'c>,
        class: usize,
        field: &str,
        method: &str,
    ) -> Option<Made> {
        if scopes.objects.replaced.contains(&(field, method)) {
            return None;
        }
        let held = self.held(scopes, class, field)?;
        let mut made = self.method_on(scopes, held.class, held.found, held.at, method)?;
        made.typed = held.typed;
        Some(made)
    }

    /// The call of `method` on `self.field` at `at` of a Python file.
    pub(super) fn on_self_field(
        &self,
        scopes: &Scopes<'c>,
        at: usize,
        field: &str,
        method: &str,
    ) -> Option<Made> {
        let (class, of_class) = scopes.object_of(scopes.innermost(at)?, "self", at)?;
        if of_class {
            return None;
        }
        self.on_field(scopes, scopes.scopes[class].start, field, method)
    }

    /// The call of `method` on the own object or class `name` of the method
    /// around `at`, as `self.create()` (0903). Only for a class of the module.
    pub(super) fn on_own(
        &self,
        scopes: &Scopes<'c>,
        at: usize,
        name: &str,
        method: &str,
    ) -> Option<Made> {
        let (class, _) = scopes.object_of(scopes.innermost(at)?, name, at)?;
        let class = &scopes.scopes[class];
        if class.parent != Some(0) || scopes.objects.patched.contains(&(name, method)) {
            return None;
        }
        let start = class.start;
        let body = scopes.objects.classes.get(&start)?;
        self.method_on(scopes, body.name, (Some(start), Vec::new()), at, method)
    }

    /// The class of the field, from the class or else from the first class above
    /// it in the file that binds it.
    pub(super) fn held(&self, scopes: &Scopes<'c>, class: usize, field: &str) -> Option<Held<'c>> {
        match self.decided(scopes, class, field) {
            Decision::Sure(held) => return Some(held),
            Decision::Unsure => return None,
            Decision::Absent => {}
        }
        let above = if scopes.python {
            self.python_classes
                .get_or_init(|| read_self_classes(self.content))
                .as_ref()
                .map(|classes| classes.above(class))
        } else {
            self.script_classes
                .get_or_init(|| ScriptClasses::read(self.path, self.content))
                .as_ref()
                .map(|classes| classes.above(class))
        };
        for base in above.unwrap_or_default() {
            match self.decided(scopes, base, field) {
                Decision::Sure(held) => return Some(held),
                Decision::Unsure => return None,
                Decision::Absent => {}
            }
        }
        None
    }

    /// What the class itself says of the field, decided once.
    fn decided(&self, scopes: &Scopes<'c>, class: usize, field: &str) -> Decision<'c> {
        match scopes.objects.fields.get(&(class, field)) {
            Some(entry) => entry
                .decided
                .get_or_init(|| scopes.decide(class, field, &entry.places))
                .clone(),
            None => scopes.decide(class, field, &[]),
        }
    }
}

impl<'c> Scopes<'c> {
    fn decide(&self, class: usize, field: &str, places: &[Place<'c>]) -> Decision<'c> {
        if let Some(body) = self.objects.classes.get(&class) {
            // Anything else than the assignments that were read binds the name,
            // such as a `def` or a loop, or `Kit.db = ..` is written.
            let bound = self.scopes[body.scope]
                .names
                .get(field)
                .map_or(0, |name| name.places.len());
            let read = places.iter().filter(|place| place.in_body).count();
            if bound > read || self.objects.patched.contains(&(body.name, field)) {
                return Decision::Unsure;
            }
        }
        let declared = places.iter().any(|place| place.declared);
        let mut held: Option<Held<'c>> = None;
        for place in places.iter().filter(|place| !declared || place.declared) {
            let (name, at, typed) = match place.says {
                Says::Nothing => continue,
                Says::Unsure => return Decision::Unsure,
                Says::Made(name, at) => (name, at, false),
                Says::Written(name, at) => (name, at, true),
                Says::Taken(name, at) => match self.variable(name, at) {
                    Some(taken) if taken.source == Source::Parameter && taken.path.len == 0 => {
                        (taken.class, taken.made_at, true)
                    }
                    _ => return Decision::Unsure,
                },
            };
            let found = if typed {
                self.type_at(name, at)
            } else {
                self.class_at(name, at)
            };
            let Some(found) = found else {
                return Decision::Unsure;
            };
            held = Some(match held.take() {
                Some(one) if one.class != name || one.found != found => return Decision::Unsure,
                Some(one) => Held {
                    typed: one.typed || typed,
                    ..one
                },
                None => Held {
                    class: name,
                    found,
                    at,
                    typed,
                },
            });
        }
        held.map_or(Decision::Absent, Decision::Sure)
    }
}

impl Scopes<'_> {
    /// The modules that `a.b` of `a.b.Kit` at `at` of Python can be, when it is
    /// surely a module that the file imports (0904). The doubts are those of
    /// [`Receivers::on_class`] about the path.
    pub(super) fn class_through(&self, path: &str, at: usize) -> Option<Vec<ModuleRef>> {
        let (module, _) = path.rsplit_once('.')?;
        let root = module.split('.').next().unwrap_or(module);
        let from = self.find(module, at);
        let sure = !from.is_empty()
            && !self.objects.dropped.contains(root)
            && !self.objects.types.hides(root, at)
            && !self.also_other(root, at)
            && !self.gives_a_part_of(path);
        sure.then_some(from)
    }

    /// Whether the scope that binds `name` around `at` also binds it to
    /// something that no import gives, before the call or after it (0850).
    fn also_other(&self, name: &str, at: usize) -> bool {
        let mut open = self.innermost(at);
        while let Some(i) = open {
            let scope = &self.scopes[i];
            if let Some(bound) = scope.names.get(name) {
                return bound.other && !bound.modules.is_empty();
            }
            open = scope.parent;
        }
        false
    }

    /// Whether the file gives a name behind the first dot of `callee` another
    /// value, as `Kit.create = other` does for `kit.Kit.create()`. The name
    /// before it can be any, as a class can have more than one in a file. A
    /// method that sets it on its own object says nothing of the class (0850).
    fn gives_a_part_of(&self, callee: &str) -> bool {
        let mut parts = callee.split('.').skip(1);
        parts.any(|part| {
            self.objects
                .patched
                .iter()
                .any(|&(object, name)| name == part && !matches!(object, "self" | "cls"))
        })
    }

    /// Whether the one binding of `name` is the class that starts at `start`,
    /// and the code at `at` does not run before that class is bound (0850).
    fn bound_class(&self, name: &str, start: usize, at: usize) -> bool {
        let class = self.objects.classes.get(&start);
        if !class.is_some_and(|class| class.name == name) {
            return false;
        }
        let mut open = self.innermost(at);
        while let Some(i) = open {
            let scope = &self.scopes[i];
            if scope.runs_later(at) {
                return true;
            }
            if scope.kind == Kind::Class && scope.start == start {
                return false;
            }
            open = scope.parent;
        }
        start < at
    }
}

impl<'c> Receivers<'c> {
    /// `Kit.name()` of Python, where `Kit` is surely one class, and
    /// `kit.Kit.name()` with a module that is imported (0850).
    pub(super) fn on_class(
        &self,
        scopes: &Scopes<'c>,
        callee: &str,
        at: usize,
        method: &str,
    ) -> Option<Made> {
        let (path, _) = callee.rsplit_once('.')?;
        // Python changes such a name to hold the class that it is written in.
        if method.starts_with("__") && !method.ends_with("__") {
            return None;
        }
        let root = path.split('.').next().unwrap_or(path);
        if scopes.objects.dropped.contains(root)
            || scopes.objects.types.hides(root, at)
            || scopes.also_other(root, at)
            || scopes.gives_a_part_of(callee)
        {
            return None;
        }
        let Some((module, class)) = path.rsplit_once('.') else {
            let found = scopes.class_at(path, at)?;
            if found
                .0
                .is_some_and(|start| !scopes.bound_class(path, start, at))
            {
                return None;
            }
            let mut made = self.method_on(scopes, path, found, at, method)?;
            made.on_class = true;
            made.given = scopes.objects.gives(path, method);
            return Some(made);
        };
        let from = scopes.find(module, at);
        (!from.is_empty()).then(|| Made {
            method: method.to_string(),
            own: None,
            above: None,
            from,
            within: Some(class.to_string()),
            on_class: true,
            only: false,
            typed: false,
            otherwise: None,
            returned: None,
            all: Vec::new(),
            field: None,
            given: scopes.objects.gives(path, method),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the file says of the call marked by `~`.
    fn made_of(file: &str, content: &str) -> Option<Made> {
        let at = content.find('~').expect("a place");
        let content = content.replacen('~', "", 1);
        let start = &content[at..];
        let end = at + start.find(')').expect("a call") + 1;
        let text = &content[at..end];
        let mut callee = text[..text.len() - 2].to_string();
        // As the extractors store it.
        if file.ends_with(".ts") && callee.contains(['!', '#', '?']) {
            let method = callee.rsplit('.').next().unwrap_or_default().to_string();
            callee = match callee.split_once("?.") {
                Some((object, _)) if !object.contains('.') => format!("{object}.{method}"),
                _ => method,
            };
        }
        let call = CallEdge {
            caller_name: "f".to_string(),
            caller_file: file.into(),
            callee_name: callee,
            callee_file: None,
            call_kind: CallKind::MethodCall,
            resolution_status: crate::index::call_graph::ResolutionStatus::Resolved,
            confidence: 1.0,
            evidence: format!("method_call:{text}"),
            self_type: None,
            args: None,
            at: Some(at),
        };
        Receivers::new(file, &content).made(&call, |_| true)
    }

    /// The class that the call marked by `~` is made on, as `Kit`, with `?`
    /// when it is from a written type; `-` for none.
    fn class_of(file: &str, content: &str) -> String {
        match made_of(file, content) {
            // Only a return type can say it (0903).
            Some(made) if made.returned.is_some() => "-".to_string(),
            Some(made) => {
                let class = made
                    .own
                    .or(made.within)
                    .or_else(|| made.from.first().and_then(|of| of.member.clone()))
                    .unwrap_or_default();
                if made.typed {
                    format!("{class}?")
                } else {
                    class
                }
            }
            None => "-".to_string(),
        }
    }

    fn check(file: &str, expected: &str, cases: &[&str]) {
        for content in cases {
            assert_eq!(class_of(file, content), expected, "{content}");
        }
    }

    const PY: &str = "from kit import Kit, Other\n";
    const TS: &str = "import { Kit, Other } from './kit';\n";

    fn py(cases: &[&str]) -> Vec<String> {
        cases.iter().map(|case| format!("{PY}{case}")).collect()
    }

    fn ts(cases: &[&str]) -> Vec<String> {
        cases.iter().map(|case| format!("{TS}{case}")).collect()
    }

    fn each(file: &str, expected: &str, cases: Vec<String>) {
        for content in &cases {
            check(file, expected, &[content.as_str()]);
        }
    }

    #[test]
    fn a_field_of_a_python_class() {
        let made = py(&[
            "class A:\n    def __init__(self):\n        self.db = Kit()\n    def f(self):\n        ~self.db.run()\n",
            "class A:\n    def __init__(self):\n        self.db = None\n    def s(self):\n        self.db = Kit()\n    def f(self):\n        ~self.db.run()\n",
            "class A:\n    def f(self):\n        ~self.db.run()\n    def s(self):\n        self.db = Kit()\n",
            "class A:\n    db = Kit()\n    def f(self):\n        g = lambda: ~self.db.run()\n",
            "class A:\n    def __init__(self):\n        self.db = Kit()\n    def f(self):\n        def g():\n            ~self.db.run()\n",
        ]);
        each("a.py", "Kit", made);
        let typed = py(&[
            "class A:\n    def __init__(self):\n        self.db: Kit = make()\n    def f(self):\n        ~self.db.run()\n",
            "class A:\n    db: Kit\n    def f(self):\n        ~self.db.run()\n",
            "@dataclass\nclass A:\n    db: \"Kit | None\" = None\n    def f(self):\n        ~self.db.run()\n",
            "class A:\n    db: Optional[Kit] = field(default=None)\n    def f(self):\n        ~self.db.run()\n",
            "class A:\n    def __init__(self, db: Kit):\n        self.db = db\n    def f(self):\n        ~self.db.run()\n",
            "class A:\n    def __init__(self, db: None | Kit = None):\n        self.db = db\n    def f(self):\n        ~self.db.run()\n",
            "class Base:\n    def __init__(self, db: Kit):\n        self.db = db\nclass A(Base):\n    def f(self):\n        ~self.db.run()\n",
        ]);
        each("a.py", "Kit?", typed);
    }

    #[test]
    fn a_field_of_a_python_class_that_is_not_sure() {
        let with = |more: &str| {
            format!(
                "{PY}class A:\n    def __init__(self):\n        self.db = Kit()\n    def s(self, x):\n        {more}\n    def f(self):\n        ~self.db.run()\n"
            )
        };
        for more in [
            "self.db = Other()",
            "self.db = x",
            "self.db = make()",
            "self.db: Other = x",
            "for self.db in x:\n            pass",
            "with x as self.db:\n            pass",
            "self.db, a = x",
            "self.db += 1",
            "del self.db",
            "self.db.run = print",
        ] {
            check("a.py", "-", &[with(more).as_str()]);
        }
        let other = py(&[
            "class A:\n    def __init__(self):\n        self.db = Kit()\n    @staticmethod\n    def f(self):\n        ~self.db.run()\n",
            "class A:\n    def __init__(self):\n        self.db = Kit()\n    @classmethod\n    def f(self):\n        ~self.db.run()\n",
            "class A:\n    def __init__(self):\n        self.db = Kit()\n    def f(self):\n        def g(self):\n            ~self.db.run()\n",
            "class A:\n    def __init__(self):\n        self.db = Kit()\n    def f(self):\n        self = other\n        ~self.db.run()\n",
            "class A:\n    def __init__(self):\n        self.db = Kit()\n    def f(self, x=~self.db.run()):\n        pass\n",
            "class A:\n    def __init__(self):\n        self.db = Kit()\n    @classmethod\n    def s(cls):\n        cls.db = Other()\n    def f(self):\n        ~self.db.run()\n",
            "class A:\n    def __init__(self):\n        self.db = Kit()\n    def f(self):\n        ~self.db.run()\nA.db = other\n",
            "class A:\n    def __init__(self):\n        self.db = Kit()\n    @property\n    def db(self):\n        pass\n    def f(self):\n        ~self.db.run()\n",
            "class A:\n    db, x = y\n    def s(self):\n        self.db = Kit()\n    def f(self):\n        ~self.db.run()\n",
            "class Base:\n    def __init__(self):\n        self.db = Kit()\nclass A(Base, Unknown.Thing):\n    def f(self):\n        ~self.other.run()\n",
            "from x import Base\nclass A(Base):\n    def f(self):\n        ~self.db.run()\n",
            "class A:\n    def __init__(self, db: Kit):\n        db = other\n        self.db = db\n    def f(self):\n        ~self.db.run()\n",
            "class A:\n    db: list[Kit]\n    def f(self):\n        ~self.db.run()\n",
            "class A:\n    db: Kit | Other\n    def f(self):\n        ~self.db.run()\n",
        ]);
        each("a.py", "-", other);
    }

    #[test]
    fn a_typed_parameter_or_variable_of_python() {
        let typed = py(&[
            "def f(kit: Kit):\n    ~kit.run()\n",
            "def f(kit: Kit = None):\n    ~kit.run()\n",
            "def f(kit: \"Kit\"):\n    def g():\n        ~kit.run()\n",
            "kit: Kit = make()\n~kit.run()\n",
            "def f():\n    kit: Optional[Kit] = x.get()\n    ~kit.run()\n",
            "def f(kit: Optional[\"Kit\"] = None):\n    ~kit.run()\n",
            "def f(kit: typing.Optional['Kit']):\n    ~kit.run()\n",
            "def f(kit: \"Optional[Kit]\"):\n    ~kit.run()\n",
            "def f(kit: \"Kit\" | None):\n    ~kit.run()\n",
            "if TYPE_CHECKING:\n    from other import Kit\ndef f(kit: Kit):\n    ~kit.run()\n",
            "def f[T: Kit](kit: Kit, x: T):\n    ~kit.run()\n",
        ]);
        each("a.py", "Kit?", typed);
        let not = py(&[
            "def f(kit: Kit, x=~kit.run()):\n    pass\n",
            "def f(kit: Kit):\n    def g(kit):\n        ~kit.run()\n",
            "def f(*kit: Kit):\n    ~kit.run()\n",
            "def f(kit: type[Kit]):\n    ~kit.run()\n",
            "def f(kit: Optional[\"list[Kit]\"]):\n    ~kit.run()\n",
            "def f(kit: \"Kit\" | \"Other\"):\n    ~kit.run()\n",
            "def f[Kit](kit: Kit):\n    ~kit.run()\n",
            "class Box[Kit]:\n    def f(self, kit: Kit):\n        ~kit.run()\n",
            "def f[T, Kit: Other](kit: Kit):\n    ~kit.run()\n",
            "def f(kit: Unknown):\n    ~kit.run()\n",
        ]);
        each("a.py", "-", not);
    }

    #[test]
    fn a_field_of_a_script_class() {
        let typed = ts(&[
            "class A { repo: Kit; f() { ~this.repo.run(); } }",
            "class A { repo?: Kit | null; f() { ~this.repo?.run(); } }",
            "class A { #repo: Kit; f() { ~this.#repo.run(); } }",
            "class A { repo!: Kit | undefined; f() { ~this.repo!.run(); } }",
            "class A { constructor(private repo: Kit) {} f() { ~this.repo.run(); } }",
            "class A { constructor(readonly repo: Kit) { this.repo = x; } f() { [1].map(() => ~this.repo.run()); } }",
            "class A { constructor(repo: Kit) { this.repo = repo; } f() { ~this.repo.run(); } }",
            "class B { repo: Kit; } class A extends B { f() { ~this.repo.run(); } }",
        ]);
        each("a.ts", "Kit?", typed);
        let made = ts(&[
            "class A { repo = new Kit(); f() { ~this.repo.run(); } }",
            "class A { constructor() { this.repo = new Kit(); } f() { ~this.repo.run(); } }",
            "class A { repo = null; s() { this.repo = new Kit(); } f() { ~this.repo.run(); } }",
        ]);
        each("a.ts", "Kit", made);
    }

    #[test]
    fn a_field_of_a_script_class_that_is_not_sure() {
        let with = |more: &str| {
            format!(
                "{TS}class A {{ repo = new Kit(); s(x) {{ {more} }} f() {{ ~this.repo.run(); }} }}"
            )
        };
        for more in [
            "this.repo = new Other();",
            "this.repo = x;",
            "this.repo ??= new Kit();",
            "[this.repo] = x;",
            "for (this.repo of x) {}",
            "delete this.repo;",
            "this['repo'] = x;",
            "this.repo.run = x;",
        ] {
            check("a.ts", "-", &[with(more).as_str()]);
        }
        let other = ts(&[
            "class A { repo: Kit; static f() { ~this.repo.run(); } }",
            "class A { repo: Kit; f() { function g() { ~this.repo.run(); } } }",
            "class A { repo: Kit; f() { return { g() { ~this.repo.run(); } }; } }",
            "class A { repo: Kit; f() { class B { g() { ~this.repo.run(); } } } }",
            "class A { repo: Partial<Kit>; f() { ~this.repo.run(); } }",
            "class A { repo: Kit | Other; f() { ~this.repo.run(); } }",
            "class A<Kit> { repo: Kit; f() { ~this.repo.run(); } }",
            "class A { get repo(): Kit { return x; } f() { ~this.repo.run(); } }",
            "class B { repo: Kit; } class A extends B { repo: any; f() { ~this.repo.run(); } }",
            "import B from './b'; class A extends B { f() { ~this.repo.run(); } }",
        ]);
        each("a.ts", "-", other);
    }

    #[test]
    fn a_call_on_a_class_of_python() {
        check(
            "a.py",
            "Kit",
            &[
                "from kit import Kit\n~Kit.create()",
                "from kit import Kit as K\n~K.create()",
                "def f():\n    from .kit import Kit\n    ~Kit.create()",
                "class Kit:\n    pass\n~Kit.create()",
                "class Kit:\n    def f(self):\n        ~Kit.create()",
                "def f():\n    ~Kit.create()\nclass Kit:\n    pass",
                "from pkg import kit\n~kit.Kit.create()",
                "import pkg.kit as k\n~k.Kit.create()",
                "import pkg.kit\n~pkg.kit.Kit.create()",
                "from kit import Kit\nclass A:\n    def f(self):\n        self.create = 1\n        ~Kit.create()",
                // As for `Kit()`.
                "if TYPE_CHECKING:\n    from kit import Kit\n~Kit.create()",
            ],
        );
    }

    #[test]
    fn a_name_that_is_not_surely_the_class() {
        check(
            "a.py",
            "-",
            &[
                "from kit import Kit\ndef f(Kit):\n    ~Kit.create()",
                "from kit import Kit\nKit = other\n~Kit.create()",
                "from kit import Kit\n~Kit.create()\nKit = other",
                "from pkg import kit\n~kit.Kit.create()\nkit = other",
                "class Kit:\n    pass\nKit = other\n~Kit.create()",
                "class Kit:\n    pass\ndef f():\n    global Kit\n    Kit = 1\ndef g():\n    ~Kit.create()",
                "from kit import Kit\nKit.create = other\n~Kit.create()",
                "from kit import Kit\nfor Kit in kinds:\n    ~Kit.create()",
                "class A:\n    class Kit:\n        pass\nfor Kit in kinds:\n    ~Kit.create()",
                "class Kit:\n    x = ~Kit.create()",
                "class Kit:\n    def f(self, x=~Kit.create()):\n        pass",
                "~Kit.create()\nclass Kit:\n    pass",
                "from kit import Kit\ndef f[Kit]():\n    ~Kit.create()",
                "from kit import Kit\n~Kit.__create()",
                "kit = make()\n~kit.create()",
                "from pkg import kit\nkit.Kit = other\n~kit.Kit.create()",
                "from pkg import kit\nkit.Kit.create = other\n~kit.Kit.create()",
                "import pkg\ndef f(pkg):\n    ~pkg.Kit.create()",
                "from pkg import kit\nfrom pkg.kit import Kit\nKit.create = other\n~kit.Kit.create()",
                "from pkg import kit\nfrom pkg.kit import Kit\nkit.Kit.create = other\n~Kit.create()",
                "import pkg.kit\npkg.kit = other\n~pkg.kit.Kit.create()",
            ],
        );
    }

    /// What is tried for the call marked by `~`, one after the other: a class,
    /// with `?` for a written type, `make()` for what a function returns and
    /// `[Kit].make()` for what a method on `Kit` returns, with `await`.
    fn tried(made: Option<&Made>) -> String {
        let Some(made) = made else {
            return String::new();
        };
        // One of each binding (0905).
        if !made.all.is_empty() {
            let each: Vec<String> = made.all.iter().map(|one| tried(Some(one))).collect();
            return each.join(" & ");
        }
        let one = match made.returned.as_deref() {
            Some(returned) => {
                let awaited = if returned.awaited { "await " } else { "" };
                let of = match (&returned.method, &returned.function) {
                    (Some(call), _) => format!("[{}].{}", tried(Some(call)), call.method),
                    (None, Some(function)) => function.name.clone(),
                    (None, None) => String::new(),
                };
                format!("{awaited}{of}()")
            }
            None => {
                let class = made.own.clone().or_else(|| made.within.clone());
                let class = class
                    .or_else(|| made.from.first().and_then(|of| of.member.clone()))
                    .unwrap_or_default();
                let typed = if made.typed { "?" } else { "" };
                format!("{class}{typed}")
            }
        };
        match made.otherwise.as_deref() {
            Some(next) => format!("{one}, {}", tried(Some(next))),
            None => one,
        }
    }

    fn says(content: &str) -> String {
        tried(made_of("a.py", content).as_ref())
    }

    #[test]
    fn a_variable_that_a_call_gives_its_value() {
        for (content, expected) in [
            ("x = make()\n~x.run()", "make()"),
            ("x = await make()\n~x.run()", "await make()"),
            ("from lib import make\nx = make()\n~x.run()", "make, make()"),
            // A method of `lib` is the second reading, after that of a module.
            // `make` can be a class of `lib` too (0904), as for `x = make()`.
            ("import lib\nx = lib.make()\n~x.run()", "make, [].make()"),
            (
                "def make():\n    pass\nx = make()\n~x.run()",
                "make, make()",
            ),
            (
                "from kit import Kit\nx = Kit.load()\n~x.run()",
                // `Kit` can be a module with a class `load` (0904).
                "load, [Kit].load()",
            ),
            (
                "from kit import Kit\nk = Kit()\nx = k.make()\n~x.run()",
                "[Kit, Kit()].make()",
            ),
            (
                "from kit import Kit\nx: Kit = make()\n~x.run()",
                "Kit?, make()",
            ),
            (
                "from kit import Kit\ndef f(k: Kit):\n    x = k.make()\n    ~x.run()",
                "[Kit?].make()",
            ),
            (
                "class A:\n    def f(self):\n        x = self.make()\n        ~x.run()",
                "[A].make()",
            ),
        ] {
            assert_eq!(says(content), expected, "{content}");
        }
        for content in [
            "def f(make):\n    x = make()\n    ~x.run()",
            "def f():\n    make = other\n    x = make()\n    ~x.run()",
            "x = make()\nx.run = other\n~x.run()",
            "x = x.next()\n~x.run()",
            "def f():\n    x = x.next()\n    ~x.run()",
        ] {
            assert_eq!(says(content), "", "{content}");
        }
    }

    #[test]
    fn a_variable_of_python_with_several_bindings_says_each_of_them() {
        for (content, expected) in [
            ("x = make()\nx = other()\n~x.run()", "make() & other()"),
            (
                "from kit import Kit\ndef f(x: Kit):\n    x = make()\n    ~x.run()",
                "Kit? & make()",
            ),
            // One binding beside `None` is as one alone.
            ("x = None\nx = make()\n~x.run()", "make()"),
        ] {
            assert_eq!(says(content), expected, "{content}");
        }
        let behind = "import lib\nkit = lib.Kit()\nkit = other()\n~kit.run()";
        assert_eq!(made_of("a.py", behind).map(|made| made.all.len()), Some(2));
        // `x.next` is asked of the binding itself.
        let itself = "from kit import Kit\nx = Kit()\nx = x.next()\n~x.run()";
        assert_eq!(says(itself), "");
    }

    /// Each name of the row is asked for each binding of the next one, twice.
    #[test]
    fn a_row_of_names_with_several_bindings_has_a_limit() {
        let row = |last: usize| {
            let mut content = "from kit import Kit\nx0 = Kit()\nx0 = Kit()\n".to_string();
            for next in 1..=last {
                let line = format!("x{next} = x{}.make()\n", next - 1);
                content.push_str(&line.repeat(2));
            }
            format!("{content}~x{last}.run()")
        };
        assert_ne!(says(&row(2)), "");
        assert_eq!(says(&row(3)), "");
    }

    #[test]
    fn a_python_class_behind_a_module() {
        check(
            "a.py",
            "Kit",
            &[
                "import lib\nkit = lib.Kit()\n~kit.run()",
                "from pkg import lib\nkit = lib.Kit()\n~kit.run()",
                "import a.b\nkit = a.b.Kit()\n~kit.run()",
                "import a.b as lib\nkit = lib.Kit(1)\n~kit.run()",
                "import lib\nclass A:\n    def __init__(self):\n        self.db = lib.Kit()\n    def f(self):\n        ~self.db.run()",
                "import lib\nclass A:\n    db = lib.Kit()\n    def f(self):\n        ~self.db.run()",
            ],
        );
        check(
            "a.py",
            "Kit?",
            &[
                "import lib\ndef f(kit: lib.Kit):\n    ~kit.run()",
                "import lib\ndef f(kit: \"lib.Kit\" | None = None):\n    ~kit.run()",
                "import lib\ndef f(kit: Optional[lib.Kit]):\n    ~kit.run()",
                "import lib\ndef f(kit: lib.Kit[int]):\n    ~kit.run()",
                "if TYPE_CHECKING:\n    import lib\ndef f(kit: \"lib.Kit\"):\n    ~kit.run()",
                "import lib\nkit: lib.Kit = x\n~kit.run()",
                "import lib\nclass A:\n    db: lib.Kit\n    def f(self):\n        ~self.db.run()",
                "import lib\nclass A:\n    def __init__(self, db: lib.Kit):\n        self.db = db\n    def f(self):\n        ~self.db.run()",
            ],
        );
    }

    #[test]
    fn a_name_in_front_that_is_not_surely_a_module() {
        check(
            "a.py",
            "-",
            &[
                "import lib\ndef f(lib):\n    kit = lib.Kit()\n    ~kit.run()",
                "import lib\ndef f():\n    lib = other()\n    kit = lib.Kit()\n    ~kit.run()",
                "import lib\nlib = other\nkit = lib.Kit()\n~kit.run()",
                "lib = other\nkit = lib.Kit()\n~kit.run()",
                "class Outer:\n    pass\nkit = Outer.Inner()\n~kit.run()",
                "import pkg\nkit = pkg.mod.Kit()\n~kit.run()",
                "import lib\nlib.Kit = x\nkit = lib.Kit()\n~kit.run()",
                "import lib\nlib.Kit.run = x\nkit = lib.Kit()\n~kit.run()",
                "import lib\nfrom lib import Kit\nKit.run = x\nkit = lib.Kit()\n~kit.run()",
                "import lib\nkit = lib.Kit()\nkit.run = x\n~kit.run()",
                "import lib\nkit = await lib.Kit()\n~kit.run()",
                "import lib\ndef f(lib, kit: lib.Kit):\n    ~kit.run()",
            ],
        );
    }

    #[test]
    fn a_written_type_beside_a_class_behind_a_module() {
        let base = "import lib\nfrom kit import Kit\n";
        // What is made comes first for a variable, as with a plain name.
        assert_eq!(
            says(&format!("{base}kit: Kit = lib.Sub()\n~kit.run()")),
            "Sub, Kit?, [].Sub()"
        );
        // A field keeps its type: the module can be from outside the project.
        let field = |written: &str| {
            format!(
                "{base}class A:\n    def __init__(self):\n        self.db: {written} = lib.Sub()\n    def f(self):\n        ~self.db.run()"
            )
        };
        check("a.py", "Kit?", &[field("Kit").as_str()]);
        check("a.py", "Sub", &[field("Kit | Other").as_str()]);
    }

    #[test]
    fn a_method_of_a_class_behind_a_module_that_is_made_in_place() {
        // Also read as a function of the module, by its return type (0908).
        for (object, expected) in [
            ("lib.Kit()", "Kit, [].Kit()"),
            ("(a.b.Kit(1))", "Kit, [b].Kit()"),
        ] {
            let content = format!("import lib\nimport a.b\n{object}.run()");
            let at = content.find(object).expect("a place");
            let call = CallEdge {
                caller_name: "f".to_string(),
                caller_file: "a.py".into(),
                callee_name: "run".to_string(),
                callee_file: None,
                call_kind: CallKind::MethodCall,
                resolution_status: crate::index::call_graph::ResolutionStatus::Resolved,
                confidence: 1.0,
                evidence: format!("method_call:{object}.run()"),
                self_type: None,
                args: None,
                at: Some(at),
            };
            let made = Receivers::new("a.py", &content).made(&call, |_| true);
            assert_eq!(tried(made.as_ref()), expected, "{content}");
        }
    }

    /// The type and the fields behind which the call marked by `~` is made, as
    /// `Ctx.nested.location`; `-` for no fields.
    fn behind_of(content: &str) -> String {
        let made = made_of("a.ts", content);
        let Some((made, field)) = made.and_then(|made| {
            let field = made.field.clone()?;
            Some((made, field))
        }) else {
            return "-".to_string();
        };
        let root = made
            .own
            .or_else(|| made.from.first().and_then(|of| of.member.clone()))
            .unwrap_or_default();
        format!("{root}.{}", field.path.join("."))
    }

    const CTX: &str = "import { Ctx, Location } from './kit';\n";

    #[test]
    fn a_call_behind_the_fields_of_a_typed_name() {
        for (content, expected) in [
            (
                "function f(ctx: Ctx) { ~ctx.location.run(); }",
                "Ctx.location",
            ),
            (
                "function f(ctx: Ctx) { ~ctx.nested.location.run(); }",
                "Ctx.nested.location",
            ),
            (
                "function f(ctx: Ctx | null) { ~ctx!.maybe?.run(); }",
                "Ctx.maybe",
            ),
            (
                "function f({ location }: Ctx) { ~location.run(); }",
                "Ctx.location",
            ),
            (
                "const f = ({ location: here }: Ctx) => { ~here.run(); };",
                "Ctx.location",
            ),
            (
                "function f({ nested: { location } }: Ctx) { ~location.run(); }",
                "Ctx.nested.location",
            ),
            (
                "function f({ a }: { a: Ctx }) { ~a.location.run(); }",
                "Ctx.location",
            ),
            (
                "function f(ctx: Ctx) { const { location } = ctx; ~location.run(); }",
                "Ctx.location",
            ),
            (
                "function f(ctx: Ctx) { const l = ctx.location; ~l.run(); }",
                "Ctx.location",
            ),
            (
                "function f(ctx: Ctx) { const n = ctx.nested; ~n.location.run(); }",
                "Ctx.nested.location",
            ),
            (
                "class S { constructor(private ctx: Ctx) {} f() { ~this.ctx.location.run(); } }",
                "Ctx.location",
            ),
            (
                "class S { ctx: Ctx; f() { const { location } = this.ctx; ~location.run(); } }",
                "Ctx.location",
            ),
            (
                "interface Own { a: Location }\nfunction f(o: Own) { ~o.a.run(); }",
                "Own.a",
            ),
            (
                "type Own = { a: Location };\nfunction f({ a }: Own) { ~a.run(); }",
                "Own.a",
            ),
        ] {
            let content = format!("{CTX}{content}");
            assert_eq!(behind_of(&content), expected, "{content}");
        }
        // A type written in place says the class itself.
        check(
            "a.ts",
            "Location?",
            &[
                "import { Location } from './kit';\nfunction f({ location }: { location: Location }) { ~location.run(); }",
            ],
        );
    }

    #[test]
    fn a_name_taken_from_a_value_says_nothing_of_its_own() {
        for content in [
            "function f({ location = other }: Ctx) { ~location.run(); }",
            "function f({ ...location }: Ctx) { ~location.run(); }",
            "function f({ [key]: location }: Ctx) { ~location.run(); }",
            "function f({ location }) { ~location.run(); }",
            "function f({ location }: any) { ~location.run(); }",
            "function f({ Location }: any) { ~Location.run(); }",
            "function f({ location }: Partial<Ctx>) { ~location.run(); }",
            "function f({ location }: Ctx & Other) { ~location.run(); }",
            "function f<Ctx>({ location }: Ctx) { ~location.run(); }",
            "function f(ctx: Ctx) { let { location } = ctx; location = x; ~location.run(); }",
            "function f(ctx: Ctx) { ctx.location.run = x; ~ctx.location.run(); }",
            "function f() { { interface Own { a: Location } function g(o: Own) { ~o.a.run(); } } }",
        ] {
            let content = format!("{CTX}{content}");
            assert_eq!(behind_of(&content), "-", "{content}");
        }
        // A destructured parameter is no class for a field of the own class.
        check(
            "a.ts",
            "-",
            &[
                "import { Ctx } from './kit';\nclass A { constructor({ a }: Ctx) { this.b = a; } f() { ~this.b.run(); } }",
            ],
        );
    }

    #[test]
    fn a_call_stored_by_one_name_takes_one_step_only() {
        check(
            "a.ts",
            "-",
            &[
                "class A { b: Kit; f() { ~this.a!.b.run(); } }",
                "class A { b: Kit; f() { ~this.a?.b!.run(); } }",
                "function f(a: Kit) { ~a!.b!.run(); }",
                "import type { Kit } from './kit';\nfunction f<Kit>(kit: Kit) { ~kit.run(); }",
                "import type { Kit } from './kit';\nclass A<Kit> { repo: Kit; f() { ~this.repo.run(); } }",
            ],
        );
    }

    #[test]
    fn a_type_only_import_counts_for_a_written_type_only() {
        check(
            "a.ts",
            "Kit?",
            &[
                "import type { Kit } from './kit';\nclass A { repo: Kit; f() { ~this.repo.run(); } }",
                "import { type Kit } from './kit';\nfunction f(kit: Kit) { ~kit.run(); }",
            ],
        );
        // The class has the name under which the module gives it.
        check(
            "a.ts",
            "Other?",
            &["import type { Other as Kit } from './kit';\nfunction f(kit: Kit) { ~kit.run(); }"],
        );
        check(
            "a.ts",
            "-",
            &[
                "import type { Kit } from './kit';\nclass A { repo = new Kit(); f() { ~this.repo.run(); } }",
                "import type { Kit } from './kit';\nconst kit = new Kit();\n~kit.run();",
                "import type { Kit } from './kit';\nfunction f(Kit, kit: Kit) { ~kit.run(); }",
                "import type * as Kit from './kit';\nfunction f(kit: Kit) { ~kit.run(); }",
                "function g() { import type { Kit } from './kit'; }\nfunction f(kit: Kit) { ~kit.run(); }",
            ],
        );
    }

    #[test]
    fn a_typed_parameter_or_variable_of_a_script() {
        let typed = ts(&[
            "function f(kit: Kit) { ~kit.run(); }",
            "function f(kit?: Kit) { ~kit?.run(); }",
            "function f(kit: Kit, x = ~kit.run()) {}",
            "const f = (kit: Kit, x = ~kit.run()) => x;",
            "class A { constructor(private kit: Kit, x = ~kit.run()) {} }",
            "function f(kit: Kit | null = null) { ~kit!.run(); }",
            "const f = (kit: Kit) => { kit = other; return () => ~kit.run(); };",
            "const kit: Kit = make();\n~kit.run();",
            // TypeScript checks what is assigned (0907).
            "let kit: Kit = make();\nkit = other;\n~kit.run();",
            "let kit: Kit;\nkit = other;\n~kit.run();",
            "let kit: Kit | null = null;\n~kit!.run();",
            "let kit: Kit | undefined;\nfunction f() { ~kit?.run(); }",
            "let kit: Kit = new Other();\nkit = other;\n~kit.run();",
        ]);
        each("a.ts", "Kit?", typed);
        // A construction that is not assigned again says the class itself.
        each(
            "a.ts",
            "Other",
            ts(&["const kit: Kit = new Other();\n~kit.run();"]),
        );
        let not = ts(&[
            "let kit: Kit;\n{ let kit; ~kit.run(); }",
            "let kit: Kit;\nfunction f(kit) { ~kit.run(); }",
            "let kit: Kit | Other;\n~kit.run();",
            "var kit: Kit;\nvar kit: Kit;\n~kit.run();",
            "function f(kit: Kit) { const kit = x; ~kit.run(); }",
            "function f(x = ~kit.run(), kit: Kit) {}",
            "function f(kit: Kit) { { let kit; ~kit.run(); } }",
            "function f(kit: Kit) { return (kit) => ~kit.run(); }",
            "function f<Kit>(kit: Kit) { ~kit.run(); }",
            "function f() { type Kit = X; const kit: Kit = make(); ~kit.run(); }",
            "function f(...kit: Kit) { ~kit.run(); }",
            "function f(kit: typeof Kit) { ~kit.run(); }",
        ]);
        each("a.ts", "-", not);
        check(
            "a.ts",
            "I?",
            &["interface I { run(): void }\nfunction f(kit: I) { ~kit.run(); }"],
        );
    }
}
