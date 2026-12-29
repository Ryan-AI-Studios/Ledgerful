//! Which classes of a file surely declare their constructor (0822).
//!
//! `new Kit()` of a script and `Kit()` of Python are linked to a constructor
//! only when the name can be nothing but that one class. Here that is decided
//! for the classes of one file, for the `#ctor:` rows of
//! [`super::rows`] and for the Python extractor.

use super::{Given, parts, read_python, text};
use crate::index::call_facts::pattern_names;
use crate::index::languages::python::{
    as_names, capture_names, imported_names, parameter_names, target_names,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tree_sitter::Node;

/// How many classes are followed above the one that is constructed, as for
/// `this.name()` (0816).
const MAX_STEPS: usize = 5;

/// The classes of a script whose `#ctor:` row is written: the only class of
/// their name in the file, outside any function and class, not `declare`, never
/// assigned again, with a `constructor` that has a body.
pub(super) fn script_classes<'c>(root: Node, content: &'c str) -> BTreeSet<&'c str> {
    let mut count: HashMap<&'c str, usize> = HashMap::new();
    let mut declaring = BTreeSet::new();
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
                    if built && !hidden {
                        declaring.insert(name);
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
    declaring.retain(|name| count.get(name) == Some(&1) && !assigned.contains(name));
    declaring
}

/// What a plain class of a Python file says of its construction.
struct PythonClass<'c> {
    /// Its body declares `__init__`.
    init: bool,
    /// Its body declares `__new__`.
    new: bool,
    /// The bases without `object`; empty for one that is no plain name.
    bases: Vec<&'c str>,
}

/// The classes of a Python file.
#[derive(Default)]
pub(crate) struct PythonClasses<'c> {
    /// Those that a call of their name surely constructs: the only class of the
    /// name in the file, outside functions and classes, without a decorator or a
    /// metaclass, and the name is bound to nothing else.
    plain: BTreeMap<&'c str, PythonClass<'c>>,
    /// The names that only `from .. import` gives.
    imported: HashSet<&'c str>,
    /// How often the functions and classes of the file bind a name too, see
    /// [`python_bindings`]. Which of them code means is not asked.
    rebound: HashMap<&'c str, usize>,
    /// The classes whose methods an object of them surely has, as far as the
    /// statement of the class says (0845).
    objects: BTreeSet<&'c str>,
}

impl<'c> PythonClasses<'c> {
    /// The classes that declare `__init__`.
    pub(super) fn declaring(&self) -> impl Iterator<Item = &'c str> {
        self.plain
            .iter()
            .filter(|(_, class)| class.init)
            .map(|(name, _)| *name)
    }

    /// The only class of their name, outside functions and classes, without a
    /// metaclass and with no other decorator than one that keeps the methods
    /// (0845).
    pub(super) fn objects(&self) -> impl Iterator<Item = &'c str> {
        self.objects.iter().copied()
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

    /// The `__init__` that a construction of `name` runs: `Ok` with its class
    /// in this file, `Err` with the imported name of a base class that has it
    /// or not. `None` when nothing is sure, also when the file binds a name on
    /// the way to something else anywhere.
    pub(crate) fn init_of<'n>(&self, mut name: &'n str) -> Option<Result<&'n str, &'n str>>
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
            if class.init {
                return Some(Ok(name));
            }
            // `__new__` makes the object in its own way, and of several bases
            // more than one can have the constructor.
            match class.bases.as_slice() {
                [base] if !class.new && !base.is_empty() => name = *base,
                _ => return None,
            }
        }
        None
    }
}

/// The names of the bases of a `class_definition` without `object`, `Base` for
/// `Base[T]`, and whether it names a metaclass.
pub(crate) fn python_bases<'c>(class: Node, content: &'c str) -> (Vec<&'c str>, bool) {
    let mut bases = Vec::new();
    let mut metaclass = false;
    let list = class.child_by_field_name("superclasses");
    for base in list.map(parts).unwrap_or_default() {
        match base.kind() {
            "keyword_argument" => {
                metaclass |= base
                    .child_by_field_name("name")
                    .is_some_and(|name| text(name, content) == "metaclass");
            }
            "identifier" if text(base, content) == "object" => {}
            "identifier" => bases.push(text(base, content)),
            // `Base[T]` is `Base` to the order of the classes (0823).
            "subscript" => bases.push(
                base.child_by_field_name("value")
                    .filter(|value| value.kind() == "identifier")
                    .map_or("", |value| text(value, content)),
            ),
            _ => bases.push(""),
        }
    }
    (bases, metaclass)
}

pub(crate) fn python_classes<'c>(root: Node, content: &'c str) -> PythonClasses<'c> {
    let mut given = Given::new();
    read_python(root, content, &mut given);
    python_classes_of(root, content, &given)
}

/// Whether every decorator of the class is one that leaves its methods as they
/// are (0845).
fn keeps_methods(class: Node, content: &str) -> bool {
    let Some(decorated) = class
        .parent()
        .filter(|parent| parent.kind() == "decorated_definition")
    else {
        return true;
    };
    parts(decorated)
        .into_iter()
        .filter(|part| part.kind() == "decorator")
        .all(|decorator| {
            let used = decorator.named_child(0).map(|used| {
                let function = used.child_by_field_name("function");
                function.filter(|_| used.kind() == "call").unwrap_or(used)
            });
            matches!(
                used.map(|used| text(used, content)),
                Some(
                    "dataclass"
                        | "dataclasses.dataclass"
                        | "total_ordering"
                        | "functools.total_ordering"
                        | "final"
                        | "typing.final"
                )
            )
        })
}

/// By class of a script, the names that it has a `get` or `set` of: a call of
/// one calls a value, not the function (0845).
pub(super) fn script_accessors<'c>(
    root: Node,
    content: &'c str,
) -> BTreeMap<&'c str, BTreeSet<&'c str>> {
    let mut found: BTreeMap<&'c str, BTreeSet<&'c str>> = BTreeMap::new();
    if !content.contains("get ") && !content.contains("set ") {
        return found;
    }
    let mut nodes = vec![root];
    let mut cursor = root.walk();
    while let Some(node) = nodes.pop() {
        if matches!(
            node.kind(),
            "class_declaration" | "abstract_class_declaration" | "class"
        ) && let Some(name) = node.child_by_field_name("name")
            && let Some(body) = node.child_by_field_name("body")
        {
            for member in parts(body) {
                let mut words = member.walk();
                if member.kind() == "method_definition"
                    && member
                        .children(&mut words)
                        .any(|word| matches!(word.kind(), "get" | "set"))
                    && let Some(accessor) = member.child_by_field_name("name")
                {
                    let class = found.entry(text(name, content)).or_default();
                    class.insert(text(accessor, content));
                }
            }
        }
        nodes.extend(node.named_children(&mut cursor));
    }
    found
}

/// What the body of a class says, or `None` when it binds `__init__` in a way
/// that is not read.
fn python_body(class: Node, content: &str) -> Option<(bool, bool)> {
    let body = class.child_by_field_name("body")?;
    let (mut init, mut new) = (false, false);
    let mut nodes: Vec<(Node, bool)> = parts(body).into_iter().map(|part| (part, true)).collect();
    while let Some((node, direct)) = nodes.pop() {
        match node.kind() {
            "function_definition" => {
                let name = node.child_by_field_name("name");
                match name.map(|name| text(name, content)) {
                    Some("__init__") if direct => init = true,
                    Some("__init__") => return None,
                    Some("__new__") => new = true,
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
                if left.is_some_and(|left| text(left, content) == "__init__") {
                    return None;
                }
            }
            _ => nodes.extend(parts(node).into_iter().map(|part| (part, false))),
        }
    }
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
        if keeps_methods(node, content) {
            classes.objects.insert(name);
        }
        // A construction of a decorated class is not followed (0822).
        if node
            .parent()
            .is_some_and(|parent| parent.kind() == "decorated_definition")
        {
            continue;
        }
        if let Some((init, new)) = python_body(node, content) {
            classes.plain.insert(name, PythonClass { init, new, bases });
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
}
