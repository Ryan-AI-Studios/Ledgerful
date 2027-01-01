//! Which classes of a file surely declare their constructor (0822).
//!
//! `new Kit()` of a script and `Kit()` of Python are linked to a constructor
//! only when the name can be nothing but that one class. Here that is decided
//! for the classes of one file, for the `#ctor:` rows of
//! [`super::rows`] and for the Python extractor.

use super::{CTOR_OF_ENUM, Given, parts, read_python, text};
use crate::index::call_facts::pattern_names;
use crate::index::languages::python::{
    as_names, capture_names, imported_names, parameter_names, target_names,
};
use crate::index::languages::typescript::{function_value, prototype_writes, script_methods};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tree_sitter::Node;

/// How many classes are followed above the one that is constructed, as for
/// `this.name()` (0816).
const MAX_STEPS: usize = 5;

/// The classes of a script whose `#ctor:` row is written: the only class of
/// their name in the file, outside any function and class, not `declare`, never
/// assigned again, with a `constructor` that has a body. Then those that are so
/// but have none, whose `#made:` row is written (0899).
pub(super) fn script_classes<'c>(
    root: Node,
    content: &'c str,
) -> (BTreeSet<&'c str>, BTreeSet<&'c str>) {
    let mut count: HashMap<&'c str, usize> = HashMap::new();
    let mut declaring = BTreeSet::new();
    let mut bare = BTreeSet::new();
    let mut assigned: HashSet<&'c str> = HashSet::new();
    // With each node, whether it is inside something that hides its classes.
    let mut nodes = vec![(root, false)];
    while let Some((node, hidden)) = nodes.pop() {
        let mut inside = hidden;
        match node.kind() {
            "class_declaration" | "abstract_class_declaration" => {
                inside = true;
                if let Some(name) = node.child_by_field_name("name") {
                    let name = text(name, content);
                    *count.entry(name).or_default() += 1;
                    let body = node.child_by_field_name("body");
                    let built = body.is_some_and(|body| {
                        parts(body).into_iter().any(|member| {
                            member.kind() == "method_definition"
                                && member.child_by_field_name("name").is_some_and(|name| {
                                    text(name, content).trim_matches(['"', '\'']) == "constructor"
                                })
                        })
                    });
                    if !hidden {
                        let all = if built { &mut declaring } else { &mut bare };
                        all.insert(name);
                    }
                }
            }
            "class"
            | "function_declaration"
            | "function_expression"
            | "generator_function"
            | "generator_function_declaration"
            | "arrow_function"
            | "method_definition"
            | "internal_module"
            | "module"
            | "ambient_declaration" => inside = true,
            "assignment_expression" | "augmented_assignment_expression" => {
                if let Some(left) = node.child_by_field_name("left")
                    && left.kind() != "member_expression"
                    && left.kind() != "subscript_expression"
                {
                    assigned.extend(pattern_names(left, content));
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
    let sure = |name: &&'c str| count.get(name) == Some(&1) && !assigned.contains(name);
    declaring.retain(sure);
    bare.retain(sure);
    (declaring, bare)
}

/// What the body of a class of Python says of `__new__`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MakesNew {
    No,
    /// A `def`, which a call of the class can be linked to.
    Def,
    /// A value that is given the name: which function runs is not read.
    Value,
}

/// What a plain class of a Python file says of its construction.
struct PythonClass<'c> {
    /// Its body declares `__init__`.
    init: bool,
    new: MakesNew,
    decorated: bool,
    /// A `dataclass`, which gets an `__init__` of its own when none is written.
    generated: bool,
    /// A base is named like an enum: a call of it looks a value up.
    enumeration: bool,
    /// The bases without `object`; empty for one that is no plain name.
    bases: Vec<&'c str>,
}

/// The classes of a Python file.
#[derive(Default)]
pub(crate) struct PythonClasses<'c> {
    /// Those that a call of their name surely constructs: the only class of the
    /// name in the file, outside functions and classes, without a metaclass and
    /// with no other decorator than one that keeps the methods, and the name is
    /// bound to nothing else.
    plain: BTreeMap<&'c str, PythonClass<'c>>,
    /// The names that only `from .. import` gives.
    imported: HashSet<&'c str>,
    /// How often the functions and classes of the file bind a name too, see
    /// [`python_bindings`]. Which of them code means is not asked.
    rebound: HashMap<&'c str, usize>,
    /// The classes whose methods an object of them surely has, as far as the
    /// statement of the class says (0845).
    objects: BTreeSet<&'c str>,
    /// Those of `objects` whose body declares neither `__init__` nor `__new__`
    /// (0899).
    bare: BTreeSet<&'c str>,
}

impl<'c> PythonClasses<'c> {
    /// The classes that declare their constructor, each with the value of its
    /// `#ctor:` row, see [`super`].
    pub(super) fn declaring(&self) -> impl Iterator<Item = (&'c str, &'static str)> {
        self.plain
            .iter()
            .filter_map(|(&name, class)| Some((name, self.ctor_row(name, class)?)))
    }

    fn ctor_row(&self, name: &str, class: &PythonClass<'_>) -> Option<&'static str> {
        // `super()` runs the `__init__` of an enum and of a decorated class as
        // it did before: an enum's is marked for it, a decorated one is not its.
        if self.is_enum(name) {
            return (class.init && !class.decorated).then_some(CTOR_OF_ENUM);
        }
        if class.init {
            return Some(if class.decorated { "__init__" } else { "" });
        }
        (class.new == MakesNew::Def).then_some("__new__")
    }

    /// The only class of their name, outside functions and classes, without a
    /// metaclass and with no other decorator than one that keeps the methods
    /// (0845).
    pub(super) fn objects(&self) -> impl Iterator<Item = &'c str> {
        self.objects.iter().copied()
    }

    /// Those of [`Self::objects`] that declare no constructor (0899).
    pub(super) fn bare(&self) -> impl Iterator<Item = &'c str> {
        self.bare.iter().copied()
    }

    /// Whether a call of `name` in the file surely makes an object of a class of
    /// the file that declares no constructor (0899).
    pub(crate) fn makes_itself(&self, name: &str) -> bool {
        self.bare.contains(name) && self.rebound(name) == 0
    }

    /// How often the file binds the name beside a `def`, `class` or `import`
    /// outside functions and classes.
    pub(crate) fn rebound(&self, name: &str) -> usize {
        self.rebound.get(name).copied().unwrap_or_default()
    }

    /// Whether only `from .. import` gives the name (0823).
    pub(crate) fn imports(&self, name: &str) -> bool {
        self.imported.contains(name)
    }

    /// Whether the file has a plain class `name`.
    pub(crate) fn has(&self, name: &str) -> bool {
        self.plain.contains_key(name)
    }

    /// The `__init__` that `super().__init__()` with the base `name` runs: `Ok`
    /// with its class in this file, `Err` with the imported name of a base
    /// class that has it or not. `None` when nothing is sure, also when the file
    /// binds a name on the way to something else anywhere. Never a `__new__`.
    pub(crate) fn init_of<'n>(&self, name: &'n str) -> Option<Result<&'n str, &'n str>>
    where
        'c: 'n,
    {
        let found = self.walk(name, true)?;
        Some(found.map(|(class, _)| class))
    }

    /// The constructor that a call of `name` runs, by the same rules: `Ok` with
    /// the class and `__init__` or `__new__`. None for an enum.
    pub(crate) fn constructed_by<'n>(
        &self,
        name: &'n str,
    ) -> Option<Result<(&'n str, &'static str), &'n str>>
    where
        'c: 'n,
    {
        if self.is_enum(name) {
            return None;
        }
        self.walk(name, false)
    }

    /// From `name` up to the first class with a constructor. For `super()` a
    /// `__new__` and a decorated class end the search.
    fn walk<'n>(
        &self,
        mut name: &'n str,
        of_super: bool,
    ) -> Option<Result<(&'n str, &'static str), &'n str>>
    where
        'c: 'n,
    {
        for _ in 0..=MAX_STEPS {
            if self.rebound(name) > 0 {
                return None;
            }
            let Some(class) = self.plain.get(name) else {
                return self.imported.contains(name).then_some(Err(name));
            };
            if of_super && class.decorated {
                return None;
            }
            if class.init {
                return Some(Ok((name, "__init__")));
            }
            match class.new {
                MakesNew::No => {}
                MakesNew::Def if !of_super => return Some(Ok((name, "__new__"))),
                MakesNew::Def | MakesNew::Value => return None,
            }
            // The `__init__` that `dataclass` writes hides those above, and of
            // several bases more than one can have the constructor.
            match class.bases.as_slice() {
                [base] if !class.generated && !base.is_empty() => name = *base,
                _ => return None,
            }
        }
        None
    }

    /// Whether the class or one above it in the file is an enum.
    fn is_enum(&self, name: &str) -> bool {
        let mut next = vec![name];
        let mut seen = HashSet::new();
        while let Some(name) = next.pop() {
            if seen.insert(name)
                && let Some(class) = self.plain.get(name)
            {
                if class.enumeration {
                    return true;
                }
                next.extend(class.bases.iter().copied());
            }
        }
        false
    }
}

/// Whether the base `name` of a class of Python gives it no method that code
/// calls: `object`, and `ABC`, `Generic` and `Protocol` when the file imports
/// them from Python itself (0898). A project can have its own `Protocol`.
fn gives_no_method(name: &str, content: &str) -> bool {
    match name {
        "object"
        | "abc.ABC"
        | "typing.Generic"
        | "typing.Protocol"
        | "typing_extensions.Generic"
        | "typing_extensions.Protocol" => true,
        "ABC" => only_from(content, name, &["abc"]),
        "Generic" | "Protocol" => only_from(content, name, &["typing", "typing_extensions"]),
        _ => false,
    }
}

/// Whether the file has `from .. import name`, and only of one of `modules`. An
/// import under this name as `Other as name` is another one.
fn only_from(content: &str, name: &str, modules: &[&str]) -> bool {
    let mut found = false;
    for (at, _) in content.match_indices("from ") {
        let Some((module, rest)) = content[at + 5..].split_once(" import ") else {
            break;
        };
        if module.contains('\n') {
            continue;
        }
        let names = match rest.trim_start().strip_prefix('(') {
            Some(list) => list.split(')').next(),
            None => rest.lines().next(),
        };
        for taken in names.unwrap_or_default().split([',', '\n']) {
            let taken = taken.split('#').next().unwrap_or_default().trim();
            let (given, bound) = taken.split_once(" as ").unwrap_or((taken, taken));
            if bound.trim() == name {
                if given.trim() != name || !modules.contains(&module.trim()) {
                    return false;
                }
                found = true;
            }
        }
    }
    found
}

/// The names of the bases of a `class_definition` without those that
/// [`gives_no_method`] names, `Base` for `Base[T]`, and whether it names a
/// metaclass other than `ABCMeta`, which leaves the methods as they are (0905).
pub(crate) fn python_bases<'c>(class: Node, content: &'c str) -> (Vec<&'c str>, bool) {
    let (bases, metaclass) = written_bases(class, content);
    (bases.into_iter().map(|(name, _)| name).collect(), metaclass)
}

/// The same, each base with its text when it is written with a dot, `lib.Base`
/// also for `lib.Base[T]`, and empty when it is not (0906).
pub(crate) fn written_bases<'c>(class: Node, content: &'c str) -> (Vec<(&'c str, &'c str)>, bool) {
    let mut bases = Vec::new();
    let mut metaclass = false;
    let list = class.child_by_field_name("superclasses");
    for base in list.map(parts).unwrap_or_default() {
        match base.kind() {
            "keyword_argument" => {
                let named = base
                    .child_by_field_name("name")
                    .is_some_and(|name| text(name, content) == "metaclass");
                let plain = base.child_by_field_name("value").is_some_and(|value| {
                    match text(value, content) {
                        "abc.ABCMeta" => true,
                        "ABCMeta" => only_from(content, "ABCMeta", &["abc"]),
                        _ => false,
                    }
                });
                metaclass |= named && !plain;
            }
            _ if gives_no_method(
                text(base.child_by_field_name("value").unwrap_or(base), content),
                content,
            ) => {}
            "identifier" => bases.push((text(base, content), "")),
            "attribute" => bases.push(("", text(base, content))),
            // `Base[T]` is `Base` to the order of the classes (0823).
            "subscript" => {
                let value = base.child_by_field_name("value");
                let of = |kind: &str| {
                    value
                        .filter(|value| value.kind() == kind)
                        .map_or("", |value| text(value, content))
                };
                bases.push((of("identifier"), of("attribute")));
            }
            _ => bases.push(("", "")),
        }
    }
    (bases, metaclass)
}

pub(crate) fn python_classes<'c>(root: Node, content: &'c str) -> PythonClasses<'c> {
    let mut given = Given::new();
    read_python(root, content, &mut given);
    python_classes_of(root, content, &given)
}

/// The decorators of a class, without the arguments of a call.
fn decorators<'c>(class: Node, content: &'c str) -> Vec<&'c str> {
    let Some(decorated) = class
        .parent()
        .filter(|parent| parent.kind() == "decorated_definition")
    else {
        return Vec::new();
    };
    parts(decorated)
        .into_iter()
        .filter(|part| part.kind() == "decorator")
        .map(|decorator| {
            let used = decorator.named_child(0).map(|used| {
                let function = used.child_by_field_name("function");
                function.filter(|_| used.kind() == "call").unwrap_or(used)
            });
            used.map_or("", |used| text(used, content))
        })
        .collect()
}

fn is_dataclass(decorator: &str) -> bool {
    matches!(decorator, "dataclass" | "dataclasses.dataclass")
}

/// Whether a decorator leaves the methods of the class as they are (0845).
fn keeps_methods(decorator: &str) -> bool {
    is_dataclass(decorator)
        || matches!(
            decorator,
            "total_ordering"
                | "functools.total_ordering"
                | "final"
                | "typing.final"
                | "runtime_checkable"
                | "typing.runtime_checkable"
                | "typing_extensions.runtime_checkable"
        )
}

/// Whether a base of the class is named like an enum: `Enum`, `enum.IntFlag`,
/// `StrEnum`, also with `[..]`.
fn names_an_enum(class: Node, content: &str) -> bool {
    let list = class.child_by_field_name("superclasses");
    list.map(parts)
        .unwrap_or_default()
        .into_iter()
        .filter(|base| base.kind() != "keyword_argument")
        .any(|base| {
            let base = text(base.child_by_field_name("value").unwrap_or(base), content);
            let last = base.rsplit('.').next().unwrap_or_default();
            // Not every `..Flag`: a `FeatureFlag` is an ordinary class.
            last.ends_with("Enum") || matches!(last, "Flag" | "IntFlag")
        })
}

/// What a script writes under one owner name.
#[derive(Default)]
struct Members<'c> {
    /// `get` and `set` of a class.
    accessors: BTreeSet<&'c str>,
    /// `static` functions of a class, and `Owner.name = function ..`.
    statics: BTreeSet<&'c str>,
    /// The other methods and fields with a function of a class body.
    body: BTreeSet<&'c str>,
    /// What is written on the prototype.
    prototype: BTreeSet<&'c str>,
}

/// A class of a script with a base.
pub(super) struct Based<'c> {
    pub(super) name: &'c str,
    pub(super) base: &'c str,
    /// The names that the class declares for itself or its objects, and those
    /// written to its prototype (0900).
    pub(super) holds: BTreeSet<&'c str>,
}

/// The classes that a script declares outside any block and that extend a plain
/// name (0898).
pub(super) fn script_bases<'c>(root: Node, content: &'c str) -> Vec<Based<'c>> {
    let mut found = Vec::new();
    if !content.contains("extends") {
        return found;
    }
    let mut written = prototype_writes(root, content);
    for statement in parts(root) {
        let class = match statement.kind() {
            "export_statement" => statement.child_by_field_name("declaration"),
            _ => Some(statement),
        };
        let Some(class) = class.filter(|class| {
            matches!(
                class.kind(),
                "class_declaration" | "abstract_class_declaration"
            )
        }) else {
            continue;
        };
        let base = parts(class)
            .into_iter()
            .filter(|part| part.kind() == "class_heritage")
            .flat_map(parts)
            .filter(|clause| clause.kind() == "extends_clause")
            .find_map(|clause| clause.child_by_field_name("value"))
            .filter(|base| base.kind() == "identifier");
        let (Some(name), Some(base), Some(body)) = (
            class.child_by_field_name("name"),
            base,
            class.child_by_field_name("body"),
        ) else {
            continue;
        };
        // With any name on the prototype, nothing above the class is sure.
        let mut holds = match written.remove(text(name, content)) {
            Some(Some(names)) => names,
            Some(None) => continue,
            None => BTreeSet::new(),
        };
        for member in parts(body) {
            if let Some(name) = member.child_by_field_name("name") {
                holds.insert(text(name, content).trim_matches(['"', '\'']));
            }
            // `constructor(private save: F)` makes a field.
            for parameter in member
                .child_by_field_name("parameters")
                .into_iter()
                .flat_map(parts)
            {
                let makes_field = parts(parameter)
                    .iter()
                    .any(|part| part.kind() == "accessibility_modifier")
                    || text(parameter, content).starts_with("readonly");
                if makes_field && let Some(pattern) = parameter.child_by_field_name("pattern") {
                    holds.insert(text(pattern, content));
                }
            }
        }
        holds.retain(|name| !name.contains(['\t', '\n']));
        found.push(Based {
            name: text(name, content),
            base: text(base, content),
            holds,
        });
    }
    found
}

/// By class or function of a script, the names that a call on an object of it
/// does not surely mean (0845): a `get` or `set`, a function that is `static`
/// only, and a method of the class body that the prototype gets again.
pub(super) fn script_hidden<'c>(
    root: Node,
    content: &'c str,
) -> BTreeMap<&'c str, BTreeSet<&'c str>> {
    let mut found: BTreeMap<&'c str, Members<'c>> = BTreeMap::new();
    if !content.contains("class") && !content.contains("function") {
        return BTreeMap::new();
    }
    // `const p = Owner.prototype`, and the `object.name = ..` of the file.
    let mut aliases: HashMap<&'c str, &'c str> = HashMap::new();
    let mut assigned: Vec<(&'c str, &'c str)> = Vec::new();
    // What `new` can be called on: no row for `exports.name` and the like.
    let mut constructible: HashSet<&'c str> = HashSet::new();
    let mut nodes = vec![root];
    let mut cursor = root.walk();
    while let Some(node) = nodes.pop() {
        match node.kind() {
            "variable_declarator" => {
                if let Some(name) = node.child_by_field_name("name")
                    && let Some(value) = node.child_by_field_name("value")
                {
                    if let Some(owner) = prototype_owner(value, content) {
                        aliases.insert(text(name, content), owner);
                    } else if value.kind() == "class" || function_value(value).is_some() {
                        constructible.insert(text(name, content));
                    }
                }
            }
            "class_declaration" | "abstract_class_declaration" | "class" => {
                if let Some(name) = node.child_by_field_name("name")
                    && let Some(body) = node.child_by_field_name("body")
                {
                    constructible.insert(text(name, content));
                    class_members(body, content, found.entry(text(name, content)).or_default());
                }
            }
            "function_declaration" | "generator_function_declaration" => {
                if let Some(name) = node.child_by_field_name("name") {
                    constructible.insert(text(name, content));
                }
            }
            "assignment_expression" => {
                assigned_member(node, content, &mut found, &mut assigned);
            }
            _ => {}
        }
        nodes.extend(node.named_children(&mut cursor));
    }
    for (object, name) in assigned {
        if let Some(&owner) = aliases.get(object) {
            found.entry(owner).or_default().prototype.insert(name);
        }
    }
    // Also `Owner.prototype = { .. }`.
    if content.contains("prototype") {
        for method in script_methods(root, content).methods.values() {
            if !method.is_static {
                let members = found.entry(method.owner).or_default();
                members.prototype.insert(method.name);
            }
        }
    }
    found
        .into_iter()
        .filter(|(owner, _)| constructible.contains(owner))
        .filter_map(|(owner, members)| {
            let mut hidden = members.accessors;
            let own = members
                .statics
                .iter()
                .filter(|name| !members.body.contains(*name) && !members.prototype.contains(*name));
            hidden.extend(own.copied());
            hidden.extend(members.body.intersection(&members.prototype).copied());
            (!hidden.is_empty()).then_some((owner, hidden))
        })
        .collect()
}

fn class_members<'c>(body: Node, content: &'c str, members: &mut Members<'c>) {
    for member in parts(body) {
        let Some(name) = member.child_by_field_name("name") else {
            continue;
        };
        let name = text(name, content);
        let mut cursor = member.walk();
        let words: Vec<&str> = member.children(&mut cursor).map(|w| w.kind()).collect();
        let statics = words.contains(&"static");
        let function = match member.kind() {
            "method_definition" if words.contains(&"get") || words.contains(&"set") => {
                members.accessors.insert(name);
                false
            }
            "method_definition" => true,
            "public_field_definition" => member
                .child_by_field_name("value")
                .and_then(function_value)
                .is_some(),
            _ => false,
        };
        if function && statics {
            members.statics.insert(name);
        } else if function {
            members.body.insert(name);
        }
    }
}

/// The `Owner` of `Owner.prototype`.
fn prototype_owner<'c>(value: Node, content: &'c str) -> Option<&'c str> {
    if value.kind() != "member_expression"
        || text(value.child_by_field_name("property")?, content) != "prototype"
    {
        return None;
    }
    let owner = value.child_by_field_name("object")?;
    (owner.kind() == "identifier").then(|| text(owner, content))
}

/// `Owner.name = function ..` and `Owner.prototype.name = ..`. Each
/// `object.name = ..` also goes to `assigned`, for an alias.
fn assigned_member<'c>(
    node: Node,
    content: &'c str,
    found: &mut BTreeMap<&'c str, Members<'c>>,
    assigned: &mut Vec<(&'c str, &'c str)>,
) {
    let Some(left) = node.child_by_field_name("left") else {
        return;
    };
    if left.kind() != "member_expression" {
        return;
    }
    let (Some(object), Some(property)) = (
        left.child_by_field_name("object"),
        left.child_by_field_name("property"),
    ) else {
        return;
    };
    let name = text(property, content);
    if object.kind() == "identifier" {
        assigned.push((text(object, content), name));
        let value = node.child_by_field_name("right");
        if value.and_then(function_value).is_some() {
            let members = found.entry(text(object, content)).or_default();
            members.statics.insert(name);
        }
    } else if let Some(owner) = prototype_owner(object, content) {
        found.entry(owner).or_default().prototype.insert(name);
    }
}

/// What the body of a class says, or `None` when it binds `__init__` in a way
/// that is not read.
fn python_body(class: Node, content: &str) -> Option<(bool, MakesNew)> {
    let body = class.child_by_field_name("body")?;
    let (mut init, mut def, mut value) = (false, false, false);
    let mut nodes: Vec<(Node, bool)> = parts(body).into_iter().map(|part| (part, true)).collect();
    while let Some((node, direct)) = nodes.pop() {
        match node.kind() {
            "function_definition" => {
                let name = node.child_by_field_name("name");
                match name.map(|name| text(name, content)) {
                    Some("__init__") if direct => init = true,
                    Some("__init__") => return None,
                    Some("__new__") if direct => def = true,
                    // In an `if` the class has it or not.
                    Some("__new__") => value = true,
                    _ => {}
                }
            }
            "class_definition" | "lambda" => {}
            "decorated_definition" => nodes.extend(
                node.child_by_field_name("definition")
                    .map(|definition| (definition, direct)),
            ),
            "assignment" => {
                let left = node.child_by_field_name("left");
                match left.map(|left| text(left, content)) {
                    Some("__init__") => return None,
                    Some("__new__") => value = true,
                    _ => {}
                }
            }
            _ => nodes.extend(parts(node).into_iter().map(|part| (part, false))),
        }
    }
    let new = match (def, value) {
        (_, true) => MakesNew::Value,
        (true, false) => MakesNew::Def,
        (false, false) => MakesNew::No,
    };
    Some((init, new))
}

/// The names that `node` binds in the function, class, loop or block that it is
/// in. `hidden` says whether a function or class is around it: outside of them
/// [`read_python`] has what a `def`, `class` or `import` binds.
fn python_bindings<'c>(node: Node, hidden: bool, content: &'c str, names: &mut Vec<&'c str>) {
    let target = match node.kind() {
        "class_definition" | "function_definition" | "lambda" => {
            if let Some(parameters) = node.child_by_field_name("parameters") {
                names.extend(parameter_names(parameters, content));
            }
            node.child_by_field_name("name").filter(|_| hidden)
        }
        "import_statement" | "import_from_statement" if hidden => {
            names.extend(imported_names(node, content));
            None
        }
        "assignment" | "augmented_assignment" | "for_statement" | "for_in_clause" => {
            node.child_by_field_name("left")
        }
        "named_expression" => node.child_by_field_name("name"),
        "with_statement" | "except_clause" => {
            names.extend(as_names(node, content));
            None
        }
        "case_clause" => {
            for pattern in parts(node) {
                if pattern.kind() == "case_pattern" {
                    capture_names(pattern, content, names);
                }
            }
            None
        }
        _ => None,
    };
    if let Some(target) = target {
        target_names(target, content, names);
    }
}

fn python_classes_of<'c>(root: Node, content: &'c str, given: &Given) -> PythonClasses<'c> {
    let mut count: HashMap<&'c str, usize> = HashMap::new();
    let mut found = Vec::new();
    let mut assigned: HashSet<&'c str> = HashSet::new();
    let mut global: HashSet<&'c str> = HashSet::new();
    let mut rebound = Vec::new();
    // With each node, whether it is inside a function or class.
    let mut nodes = vec![(root, false)];
    while let Some((node, hidden)) = nodes.pop() {
        let mut inside = hidden;
        python_bindings(node, hidden, content, &mut rebound);
        match node.kind() {
            "class_definition" => {
                inside = true;
                if let Some(name) = node.child_by_field_name("name") {
                    let name = text(name, content);
                    *count.entry(name).or_default() += 1;
                    if !hidden {
                        found.push((name, node));
                    }
                }
            }
            "function_definition" | "lambda" => inside = true,
            "assignment" | "augmented_assignment" if !hidden => {
                if let Some(left) = node.child_by_field_name("left") {
                    let mut names = Vec::new();
                    target_names(left, content, &mut names);
                    assigned.extend(names);
                }
            }
            "global_statement" => {
                global.extend(parts(node).into_iter().map(|name| text(name, content)));
            }
            _ => {}
        }
        let mut cursor = node.walk();
        nodes.extend(
            node.named_children(&mut cursor)
                .map(|child| (child, inside)),
        );
    }
    let mut classes = PythonClasses::default();
    for name in rebound {
        *classes.rebound.entry(name).or_default() += 1;
    }
    // A function that only reads the name may also say `global`.
    assigned.extend(global.into_iter().filter(|name| classes.rebound(name) > 0));
    for (name, node) in found {
        let only = given
            .get(name)
            .is_some_and(|lines| lines.len() == 1 && lines.contains(&format!("class\t{name}")));
        if count.get(name) != Some(&1) || assigned.contains(name) || !only {
            continue;
        }
        let (bases, metaclass) = python_bases(node, content);
        if metaclass {
            continue;
        }
        let decorators = decorators(node, content);
        if !decorators.iter().copied().all(keeps_methods) {
            continue;
        }
        classes.objects.insert(name);
        let body = python_body(node, content);
        if matches!(body, Some((false, MakesNew::No))) {
            classes.bare.insert(name);
        }
        if let Some((init, new)) = body {
            let class = PythonClass {
                init,
                new,
                decorated: !decorators.is_empty(),
                generated: decorators.iter().copied().any(is_dataclass),
                enumeration: names_an_enum(node, content),
                bases,
            };
            classes.plain.insert(name, class);
        }
    }
    // `given` has owned names, so they are found again in the tree.
    let mut nodes = vec![root];
    while let Some(node) = nodes.pop() {
        if node.kind() == "import_from_statement" {
            let mut cursor = node.walk();
            for name in node.children_by_field_name("name", &mut cursor) {
                let bound = name
                    .child_by_field_name("alias")
                    .or_else(|| name.child_by_field_name("name"))
                    .unwrap_or(name);
                let bound = text(bound, content);
                let from = given
                    .get(bound)
                    .is_some_and(|lines| lines.iter().all(|line| line.starts_with("from\t")));
                if from && !assigned.contains(bound) && !count.contains_key(bound) {
                    classes.imported.insert(bound);
                }
            }
        }
        let mut cursor = node.walk();
        nodes.extend(node.named_children(&mut cursor));
    }
    classes
}

#[cfg(test)]
mod tests {
    use super::{parts, python_bases};
    use crate::index::call_facts::add_call_facts;
    use std::path::Path;

    /// The names of the `#ctor:` rows of a file.
    fn built(file: &str, content: &str) -> Vec<String> {
        let mut rows = Vec::new();
        add_call_facts(Path::new(file), content, &mut rows).unwrap();
        let mut names: Vec<String> = rows
            .into_iter()
            .filter_map(|row| row.bound_name.strip_prefix("#ctor:").map(str::to_string))
            .collect();
        names.sort();
        names
    }

    fn check(file: &str, cases: &[(&str, &[&str])]) {
        for &(content, expected) in cases {
            assert_eq!(built(file, content), expected, "{content}");
        }
    }

    #[test]
    fn a_script_class_that_surely_has_a_constructor() {
        check(
            "a.ts",
            &[
                ("class A { constructor() {} }", &["A"]),
                (
                    "export default abstract class A { private constructor() {} }",
                    &["A"],
                ),
                (
                    "class A { constructor(a: number); constructor(a: any) {} }",
                    &["A"],
                ),
                ("class A {}", &[]),
                ("declare class A { constructor(a: number); }", &[]),
                ("interface A { new (): A }", &[]),
                ("const A = class { constructor() {} };", &[]),
                ("function f() { class A { constructor() {} } }", &[]),
                (
                    "class A { constructor() {} } function f() { class A {} }",
                    &[],
                ),
                ("class A { constructor() {} } A = other;", &[]),
            ],
        );
    }

    #[test]
    fn a_python_class_that_surely_has_an_init() {
        let init = "class A:\n    def __init__(self):\n        pass\n";
        let cases = [
            (init.to_string(), true),
            (
                "if x:\n    class A:\n        def __init__(self):\n            pass\n".to_string(),
                true,
            ),
            (format!("{init}A = other\n"), false),
            (format!("{init}A = wrap(A)\n"), false),
            (format!("{init}def f():\n    global A\n    A = 1\n"), false),
            (
                format!("{init}def f():\n    global A\n    return A\n"),
                true,
            ),
            // The name means something else only in there.
            (format!("{init}def f(A):\n    A = 1\n"), true),
            (format!("{init}def A():\n    pass\n"), false),
            (format!("{init}{init}"), false),
            (format!("@register\n{init}"), false),
            (init.replacen("class A:", "class A(metaclass=M):", 1), false),
            // `ABCMeta` and `runtime_checkable` change no method (0905).
            (
                init.replacen("class A:", "class A(metaclass=abc.ABCMeta):", 1),
                true,
            ),
            (
                format!(
                    "from abc import ABCMeta\n{}",
                    init.replacen("class A:", "class A(metaclass=ABCMeta):", 1)
                ),
                true,
            ),
            // From anywhere else it can be another one.
            (
                init.replacen("class A:", "class A(metaclass=ABCMeta):", 1),
                false,
            ),
            (format!("@runtime_checkable\n{init}"), true),
            (format!("@typing.runtime_checkable\n{init}"), true),
            (
                format!("@typing_extensions.runtime_checkable\n{init}"),
                true,
            ),
            (
                "class O:\n    class A:\n        def __init__(self):\n            pass\n"
                    .to_string(),
                false,
            ),
            ("class A:\n    pass\n".to_string(), false),
        ];
        for (content, linked) in cases {
            let expected: &[&str] = if linked { &["A"] } else { &[] };
            assert_eq!(built("a.py", &content), expected, "{content}");
        }
    }

    /// Each `#ctor:` row of a file with what it says.
    fn rows_of(content: &str) -> Vec<(String, String)> {
        let mut rows = Vec::new();
        add_call_facts(Path::new("a.py"), content, &mut rows).unwrap();
        let mut found: Vec<(String, String)> = rows
            .into_iter()
            .filter_map(|row| {
                let name = row.bound_name.strip_prefix("#ctor:")?.to_string();
                Some((name, row.source_path))
            })
            .collect();
        found.sort();
        found
    }

    #[test]
    fn a_python_class_says_which_constructor_a_call_of_it_runs() {
        let init = "    def __init__(self):\n        pass\n";
        let new = "    def __new__(cls):\n        pass\n";
        let cases: [(String, &[(&str, &str)]); 16] = [
            (format!("class A:\n{new}"), &[("A", "__new__")]),
            (format!("class A:\n{new}{init}"), &[("A", "")]),
            // A class below has no row: imported, it stays itself.
            (
                format!("class A:\n{new}class B(A):\n    pass\n"),
                &[("A", "__new__")],
            ),
            (
                format!("@dataclass(frozen=True)\nclass A:\n{init}"),
                &[("A", "__init__")],
            ),
            (format!("@dataclass\nclass A:\n{new}"), &[("A", "__new__")]),
            (format!("@register\nclass A:\n{new}"), &[]),
            ("from m import D\nclass A(D):\n    pass\n".to_string(), &[]),
            (format!("class A(Enum):\n{new}"), &[]),
            (format!("class A(enum.IntFlag):\n{init}"), &[("A", "enum")]),
            (format!("class A(Flag):\n{init}"), &[("A", "enum")]),
            (format!("class A(FeatureFlag):\n{init}"), &[("A", "")]),
            (
                format!("class A(str, MyEnum[int]):\n{init}class B(A):\n{init}"),
                &[("A", "enum"), ("B", "enum")],
            ),
            // Which function a value is, is not read.
            ("class A:\n    __new__ = make\n".to_string(), &[]),
            (
                "class A:\n    if X:\n        def __new__(cls):\n            pass\n".to_string(),
                &[],
            ),
            (
                format!("class A:\n{init}    if X:\n        def __new__(cls):\n            pass\n"),
                &[("A", "")],
            ),
            (
                format!("@functools.total_ordering\n@typing.final\nclass A:\n{init}"),
                &[("A", "__init__")],
            ),
        ];
        for (content, expected) in cases {
            let expected: Vec<(String, String)> = expected
                .iter()
                .map(|&(name, line)| (name.to_string(), line.to_string()))
                .collect();
            assert_eq!(rows_of(&content), expected, "{content}");
        }
    }

    #[test]
    fn the_bases_of_python_itself_are_told_from_those_of_the_project() {
        let counts = |imports: &str, base: &str| {
            let content = format!("{imports}\nclass Kit(Root, {base}):\n    pass\n");
            let mut parser = tree_sitter::Parser::new();
            parser
                .set_language(&tree_sitter_python::LANGUAGE.into())
                .unwrap();
            let tree = parser.parse(&content, None).unwrap();
            let class = parts(tree.root_node())
                .into_iter()
                .find(|node| node.kind() == "class_definition")
                .unwrap();
            python_bases(class, &content).0.len() == 2
        };
        for (imports, base) in [
            ("from abc import ABC", "ABC"),
            ("from abc import ABC, abstractmethod", "ABC"),
            ("import abc", "abc.ABC"),
            (
                "from typing import (\n    Any,\n    Generic,  # a note\n)",
                "Generic[T]",
            ),
            (
                "try:\n    from typing import Protocol\nexcept ImportError:\n    from typing_extensions import Protocol",
                "Protocol",
            ),
        ] {
            assert!(!counts(imports, base), "{imports}");
        }
        for (imports, base) in [
            (
                "from typing import Any\nfrom net import Protocol",
                "Protocol",
            ),
            (
                "from abc import abstractmethod\nfrom mine import X as ABC",
                "ABC",
            ),
            ("from typing import Any as Generic", "Generic[T]"),
            ("from mine import *", "ABC"),
            ("import typing", "Protocol"),
        ] {
            assert!(counts(imports, base), "{imports}");
        }
    }
}
