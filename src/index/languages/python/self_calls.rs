//! Which method `self.name()`, `cls.name()` and `super().name()` mean (0823).
//!
//! Only the parse knows the class around the code, so it decides here and says
//! so with the marks of `this.name` of a script (0816), see [`THIS_EVIDENCE`]
//! and [`SUPER_EVIDENCE`]. Where the order of the classes above is not known
//! from the file, the class is said too, see [`ORDER_EVIDENCE`] (0906).

use super::calls::{imported_names, parameter_names};
use crate::index::call_graph::{ORDER_EVIDENCE, SUPER_EVIDENCE, THIS_EVIDENCE};
use crate::index::module_exports::constructors::{PythonClasses, written_bases};
use std::collections::{BTreeSet, HashMap, HashSet};
use tree_sitter::Node;

/// How many classes are followed above the one around the code.
const MAX_STEPS: usize = 5;

/// Classes of Python itself that a class can have as a base without an import.
const BUILTIN_BASES: &[&str] = &[
    "ArithmeticError",
    "AssertionError",
    "AttributeError",
    "BaseException",
    "DeprecationWarning",
    "Exception",
    "IOError",
    "ImportError",
    "IndexError",
    "KeyError",
    "LookupError",
    "NotImplementedError",
    "OSError",
    "RuntimeError",
    "StopIteration",
    "TypeError",
    "UserWarning",
    "ValueError",
    "Warning",
    "bytes",
    "dict",
    "float",
    "frozenset",
    "int",
    "list",
    "set",
    "str",
    "tuple",
];

/// What a method is to the call inside it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Method<'c> {
    /// The class that declares it, for [`SelfClasses::mark`].
    pub(super) class: usize,
    /// Its first parameter, which stands for the object or the class. None for
    /// a static method and where the name is not sure.
    pub(super) receiver: Option<&'c str>,
}

struct Class<'c> {
    name: &'c str,
    start: usize,
    /// The id of the function, class or file that declares it.
    scope: usize,
    /// Empty for a base that is no name.
    bases: Vec<&'c str>,
    /// For each of `bases` its text when it is written with a dot, else empty.
    dotted: Vec<&'c str>,
    /// The class has another metaclass than `ABCMeta`.
    metaclass: bool,
    /// A base says that the class makes classes.
    meta: bool,
    /// What calling `self.name` reaches: a `def` of the body.
    functions: HashSet<&'c str>,
    /// Names that the body gives something else, or a property.
    values: HashSet<&'c str>,
    /// Names that a method assigns to its own object.
    attributes: HashSet<&'c str>,
}

/// A class in the order in which Python asks for a name.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Step<'c> {
    /// A class of the file.
    File(usize),
    /// What a `from .. import` gives under the name.
    Imported(&'c str),
    Unknown,
}

/// The order of one class.
struct Line<'c> {
    steps: Vec<Step<'c>>,
    /// How many of them are surely in this order.
    sure: usize,
    /// `self.name` is not looked up in the classes alone.
    closed: bool,
    /// Every class above is of the file and none is met twice, so that `steps`
    /// are the whole order of Python.
    all_known: bool,
}

/// What a `def` in a class body declares.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Declared {
    Method,
    Static,
    /// A property: a call of the name calls what it returns.
    Value,
}

/// Where the reader is.
#[derive(Clone, Copy)]
struct At<'c> {
    /// The id of the function, class or file around.
    scope: usize,
    /// The class whose body runs the code.
    body: Option<usize>,
    /// In a method or a function inside it: the class, the name of the object
    /// and the id of the method.
    owner: Option<(usize, &'c str, usize)>,
}

/// The classes of a file with their methods, read once.
#[derive(Default)]
pub(crate) struct SelfClasses<'c> {
    content: &'c str,
    root: usize,
    classes: Vec<Class<'c>>,
    lines: Vec<Line<'c>>,
    /// By the id of the function.
    methods: HashMap<usize, Method<'c>>,
    /// The class of each name; None when several have it.
    named: HashMap<&'c str, Option<usize>>,
    /// `Name.attribute = ..` for a name that is not the own object.
    patched: HashSet<(&'c str, &'c str)>,
    /// Names that are assigned or declared outside class bodies.
    bound: HashSet<&'c str>,
    declared: HashMap<usize, Declared>,
    /// Each class by the byte where it starts.
    starts: HashMap<usize, usize>,
    /// See [`SelfClasses::written_rows`].
    written: Vec<(&'c str, Vec<String>)>,
}

impl<'c> SelfClasses<'c> {
    /// `modules` are the names that any import of the file binds.
    pub(super) fn read(
        root: Node,
        content: &'c str,
        modules: &HashSet<&'c str>,
        imports: &PythonClasses<'c>,
    ) -> Self {
        let mut read = Self {
            content,
            root: root.id(),
            ..Self::default()
        };
        // Without recursion: a generated file can nest deeper than the stack.
        let start = At {
            scope: root.id(),
            body: None,
            owner: None,
        };
        let mut cursor = root.walk();
        let mut nodes = vec![(root, start)];
        while let Some((node, at)) = nodes.pop() {
            let inside = read.node(node, at);
            nodes.extend(
                node.named_children(&mut cursor)
                    .map(|child| (child, inside)),
            );
        }
        read.starts = (read.classes.iter().enumerate())
            .map(|(index, class)| (class.start, index))
            .collect();
        read.lines = (0..read.classes.len())
            .map(|class| read.line(class, modules, imports))
            .collect();
        read.written = read.written_classes(modules, imports);
        read
    }

    fn text(&self, node: Node) -> &'c str {
        node.utf8_text(self.content.as_bytes()).unwrap_or_default()
    }

    /// Read `node` and say where its children are.
    fn node(&mut self, node: Node, mut at: At<'c>) -> At<'c> {
        match node.kind() {
            "class_definition" => return self.class(node, at),
            "function_definition" => return self.function(node, at),
            "lambda" => at.body = None,
            "decorated_definition" => {
                if let Some(definition) = node.child_by_field_name("definition") {
                    let declared = self.decorated(node);
                    self.declared.insert(definition.id(), declared);
                }
            }
            "assignment" | "augmented_assignment" | "for_statement" | "for_in_clause" => {
                if let Some(left) = node.child_by_field_name("left") {
                    self.targets(left, at);
                    self.slots(node, left, at);
                }
            }
            "named_expression" => {
                if let Some(name) = node.child_by_field_name("name") {
                    self.targets(name, at);
                }
            }
            "as_pattern" => {
                if let Some(alias) = node.child_by_field_name("alias") {
                    self.targets(alias, at);
                }
            }
            "import_statement" | "import_from_statement" => {
                if let Some(body) = at.body {
                    let names = imported_names(node, self.content);
                    self.classes[body].values.extend(names);
                }
            }
            "global_statement" => {
                let mut cursor = node.walk();
                for name in node.named_children(&mut cursor) {
                    let name = self.text(name);
                    self.bound.insert(name);
                }
            }
            "nonlocal_statement" => {
                if let Some((_, object, method)) = at.owner {
                    let mut cursor = node.walk();
                    if node
                        .named_children(&mut cursor)
                        .any(|name| self.text(name) == object)
                        && let Some(method) = self.methods.get_mut(&method)
                    {
                        method.receiver = None;
                    }
                }
            }
            _ => {}
        }
        at
    }

    fn class(&mut self, node: Node, at: At<'c>) -> At<'c> {
        let Some(name) = node.child_by_field_name("name") else {
            return at;
        };
        let name = self.text(name);
        let index = self.classes.len();
        let (bases, metaclass) = written_bases(node, self.content);
        let (bases, dotted) = bases.into_iter().unzip();
        let meta = node
            .child_by_field_name("superclasses")
            .is_some_and(|list| {
                let mut cursor = list.walk();
                list.named_children(&mut cursor)
                    .any(|base| self.makes_classes(base))
            });
        self.classes.push(Class {
            name,
            start: node.start_byte(),
            scope: at.scope,
            bases,
            dotted,
            metaclass,
            meta,
            functions: HashSet::new(),
            values: HashSet::new(),
            attributes: HashSet::new(),
        });
        self.named
            .entry(name)
            .and_modify(|other| *other = None)
            .or_insert(Some(index));
        if let Some(body) = at.body {
            self.classes[body].values.insert(name);
        }
        At {
            scope: node.id(),
            body: Some(index),
            owner: None,
        }
    }

    /// `type`, `abc.ABCMeta` and names like them.
    fn makes_classes(&self, mut base: Node) -> bool {
        if base.kind() == "subscript"
            && let Some(value) = base.child_by_field_name("value")
        {
            base = value;
        }
        let name = match base.kind() {
            "identifier" => Some(base),
            "attribute" => base.child_by_field_name("attribute"),
            _ => None,
        };
        name.map(|name| self.text(name)).is_some_and(|name| {
            name == "type" || name.ends_with("Meta") || name.ends_with("Metaclass")
        })
    }

    fn function(&mut self, node: Node, at: At<'c>) -> At<'c> {
        let name = node.child_by_field_name("name").map(|name| self.text(name));
        let parameters = node.child_by_field_name("parameters");
        let mut inside = At {
            scope: node.id(),
            body: None,
            owner: at.owner,
        };
        let (Some(class), Some(name)) = (at.body, name) else {
            self.bound.extend(name);
            // A parameter of the name is another object.
            if let (Some((_, object, _)), Some(parameters)) = (at.owner, parameters)
                && parameter_names(parameters, self.content).contains(&object)
            {
                inside.owner = None;
            }
            return inside;
        };
        let declared = self
            .declared
            .get(&node.id())
            .copied()
            .unwrap_or(Declared::Method);
        if declared == Declared::Value {
            self.classes[class].values.insert(name);
        } else {
            self.classes[class].functions.insert(name);
        }
        let receiver = parameters
            .filter(|_| declared != Declared::Static)
            .and_then(|parameters| self.first_parameter(parameters));
        self.methods.insert(node.id(), Method { class, receiver });
        inside.owner = receiver.map(|object| (class, object, node.id()));
        inside
    }

    /// The name of the first parameter, not of `*args`.
    fn first_parameter(&self, parameters: Node) -> Option<&'c str> {
        let first = parameters.named_child(0)?;
        let name = match first.kind() {
            "identifier" => Some(first),
            "typed_parameter" => first.named_child(0),
            "default_parameter" | "typed_default_parameter" => first.child_by_field_name("name"),
            _ => None,
        };
        name.filter(|name| name.kind() == "identifier")
            .map(|name| self.text(name))
    }

    /// What the decorators make of a `def`. Those that are not named here are
    /// taken to wrap the method, which stays one.
    fn decorated(&self, node: Node) -> Declared {
        let mut declared = Declared::Method;
        let mut cursor = node.walk();
        for decorator in node.named_children(&mut cursor) {
            if decorator.kind() != "decorator" {
                continue;
            }
            let Some(mut used) = decorator.named_child(0) else {
                continue;
            };
            if used.kind() == "call"
                && let Some(function) = used.child_by_field_name("function")
            {
                used = function;
            }
            if used.kind() == "attribute"
                && let Some(last) = used.child_by_field_name("attribute")
            {
                used = last;
            }
            let name = self.text(used);
            if ["property", "lazy", "reify"]
                .iter()
                .any(|part| name.contains(part))
                || matches!(name, "setter" | "getter" | "deleter")
            {
                return Declared::Value;
            }
            if name.ends_with("staticmethod") {
                declared = Declared::Static;
            }
        }
        declared
    }

    /// What an assignment or loop gives a value.
    fn targets(&mut self, left: Node, at: At<'c>) {
        let mut nodes = vec![left];
        while let Some(node) = nodes.pop() {
            match node.kind() {
                "identifier" => {
                    let name = self.text(node);
                    match at.body {
                        Some(body) => self.classes[body].values.insert(name),
                        None => self.bound.insert(name),
                    };
                }
                "attribute" => {
                    let object = node.child_by_field_name("object");
                    let attribute = node.child_by_field_name("attribute");
                    if let (Some(object), Some(attribute)) = (object, attribute)
                        && object.kind() == "identifier"
                    {
                        let (object, attribute) = (self.text(object), self.text(attribute));
                        match at.owner {
                            Some((class, own, _)) if own == object => {
                                self.classes[class].attributes.insert(attribute);
                            }
                            _ => {
                                self.patched.insert((object, attribute));
                            }
                        }
                    }
                }
                "subscript" => {}
                _ => {
                    let mut cursor = node.walk();
                    nodes.extend(node.named_children(&mut cursor));
                }
            }
        }
    }

    /// The names in `__slots__` of a class body hold values.
    fn slots(&mut self, assignment: Node, left: Node, at: At<'c>) {
        let (Some(body), Some(right)) = (at.body, assignment.child_by_field_name("right")) else {
            return;
        };
        if self.text(left) != "__slots__" {
            return;
        }
        let mut nodes = vec![right];
        while let Some(node) = nodes.pop() {
            if node.kind() == "string_content" {
                let name = self.text(node);
                self.classes[body].values.insert(name);
            }
            let mut cursor = node.walk();
            nodes.extend(node.named_children(&mut cursor));
        }
    }

    /// What the base `name` of the class `of` is.
    fn base(
        &self,
        of: usize,
        name: &'c str,
        modules: &HashSet<&'c str>,
        imports: &PythonClasses<'c>,
    ) -> Step<'c> {
        if name.is_empty() || self.bound.contains(name) {
            return Step::Unknown;
        }
        let class = &self.classes[of];
        match self.named.get(name) {
            Some(&Some(found)) => {
                let base = &self.classes[found];
                // The one binding of a class in a function is the class itself.
                let own = usize::from(base.scope != self.root);
                let seen = imports.rebound(name) == own
                    && base.start < class.start
                    && (base.scope == self.root || base.scope == class.scope)
                    && !modules.contains(name);
                if seen {
                    Step::File(found)
                } else {
                    Step::Unknown
                }
            }
            Some(None) => Step::Unknown,
            None if imports.imports(name) && imports.rebound(name) == 0 => Step::Imported(name),
            None => Step::Unknown,
        }
    }

    /// The order in which Python asks the classes above `start`. From left to
    /// right and each with its bases first is that order only when every class
    /// is known and none is met twice. Otherwise only the classes up to the
    /// first base of the first class with several are sure.
    fn line(
        &self,
        start: usize,
        modules: &HashSet<&'c str>,
        imports: &PythonClasses<'c>,
    ) -> Line<'c> {
        let mut steps: Vec<Step<'c>> = Vec::new();
        let mut all_known = true;
        let mut split = None;
        let mut closed = false;
        let mut next = vec![Step::File(start)];
        while let Some(step) = next.pop() {
            if steps.len() > MAX_STEPS {
                all_known = false;
                break;
            }
            let Step::File(index) = step else {
                all_known = false;
                if let Step::Imported(name) = step {
                    closed |= name.ends_with("Meta") || name.ends_with("Metaclass");
                }
                steps.push(step);
                continue;
            };
            if steps.contains(&step) {
                all_known = false;
                continue;
            }
            let class = &self.classes[index];
            closed |= class.meta || class.functions.contains("__getattribute__");
            if class.bases.len() > 1 && split.is_none() {
                split = Some(steps.len() + 2);
            }
            steps.push(step);
            next.extend(
                class
                    .bases
                    .iter()
                    .rev()
                    .map(|&name| self.base(index, name, modules, imports)),
            );
        }
        let sure = match split {
            Some(split) if !all_known => split.min(steps.len()),
            _ => steps.len(),
        };
        Line {
            steps,
            sure,
            closed,
            all_known,
        }
    }

    /// See [`SelfClasses::written_rows`].
    fn written_classes(
        &self,
        modules: &HashSet<&'c str>,
        imports: &PythonClasses<'c>,
    ) -> Vec<(&'c str, Vec<String>)> {
        // `from a import *` can give any name, also that of a builtin.
        let starred = self.content.contains("import *");
        let mut found = Vec::new();
        for (index, class) in self.classes.iter().enumerate() {
            if class.scope != self.root || self.named.get(class.name) != Some(&Some(index)) {
                continue;
            }
            let mut lines: Vec<String> = class
                .bases
                .iter()
                .zip(&class.dotted)
                .map(|(&base, &path)| {
                    if base.is_empty() {
                        return self.through(path, modules, imports);
                    }
                    match self.base(index, base, modules, imports) {
                        Step::File(above) => format!("class\t{}", self.classes[above].name),
                        Step::Imported(name) => format!("base\t{name}"),
                        Step::Unknown
                            if !starred
                                && BUILTIN_BASES.contains(&base)
                                && !self.bound.contains(base)
                                && !self.named.contains_key(base)
                                && !modules.contains(base)
                                && imports.rebound(base) == 0 =>
                        {
                            format!("outside\t{base}")
                        }
                        Step::Unknown => "other".to_string(),
                    }
                })
                .collect();
            let own = "__getattribute__";
            if class.meta
                || class.metaclass
                || class.functions.contains(own)
                || class.values.contains(own)
            {
                lines.push("closed".to_string());
            }
            found.push((class.name, lines));
        }
        found
    }

    /// The line of the base `path`, written with a dot: one of a module that
    /// only an import binds (0906).
    fn through(
        &self,
        path: &str,
        modules: &HashSet<&'c str>,
        imports: &PythonClasses<'c>,
    ) -> String {
        match path.split_once('.') {
            Some((module, name))
                if name.chars().all(|c| c.is_alphanumeric() || c == '_')
                    && modules.contains(module)
                    && !self.bound.contains(module)
                    && !self.named.contains_key(module)
                    && imports.rebound(module) == 0
                    && !self.patched.contains(&(module, name)) =>
            {
                format!("through\t{path}")
            }
            _ => "other".to_string(),
        }
    }

    /// By name, the bases of each class that is the only one of its name and is
    /// declared outside functions and classes, as written (0906): `class` and
    /// the name for one of the file, `base` and an imported name, `through` and
    /// a name with a dot, `outside` and a builtin, or `other`. `closed` is a
    /// class that answers a lookup in its own way.
    pub(crate) fn written_rows(&self) -> &[(&'c str, Vec<String>)] {
        &self.written
    }

    /// Whether the file or a class gives `name` of `step` another value.
    fn held(&self, step: &Step<'c>, name: &str, above: bool) -> bool {
        match *step {
            Step::File(index) => {
                let class = &self.classes[index];
                (!above && class.attributes.contains(name))
                    || self.patched.contains(&(class.name, name))
            }
            Step::Imported(base) => self.patched.contains(&(base, name)),
            Step::Unknown => false,
        }
    }

    /// The mark of `self.name()` or `cls.name()` in a method of the class
    /// `start`: that of [`Self::mark`], and before it the class itself when the
    /// order of Python through the classes above can say what the file alone
    /// does not (0906).
    pub(super) fn self_mark(&self, start: usize, name: &str) -> Option<String> {
        let mark = self.mark(start, name, false);
        let (Some(class), Some(line)) = (self.classes.get(start), self.lines.get(start)) else {
            return mark;
        };
        let private = name.starts_with("__") && !name.ends_with("__");
        let open = !line.all_known
            && !private
            && !line.closed
            && class.scope == self.root
            && self.named.get(class.name) == Some(&Some(start))
            && !class.values.contains(name)
            && !line.steps.iter().any(|step| self.held(step, name, false));
        if !open
            || mark
                .as_deref()
                .is_some_and(|m| m.starts_with(THIS_EVIDENCE))
        {
            return mark;
        }
        let today = mark.unwrap_or_default();
        Some(format!("{ORDER_EVIDENCE}{}{today}", class.name))
    }

    pub(super) fn has_methods(&self) -> bool {
        !self.methods.is_empty()
    }

    pub(super) fn method(&self, function: usize) -> Option<Method<'c>> {
        self.methods.get(&function).copied()
    }

    pub(super) fn name(&self, class: usize) -> Option<&'c str> {
        self.classes.get(class).map(|class| class.name)
    }

    /// Where the classes of the file start that are surely above the class that
    /// starts at `start`, in the order in which Python asks them, up to the
    /// first that is not of the file (0847).
    pub(crate) fn above(&self, start: usize) -> Vec<usize> {
        let line = self.starts.get(&start).map(|&class| &self.lines[class]);
        let Some(line) = line.filter(|line| !line.closed) else {
            return Vec::new();
        };
        line.steps
            .iter()
            .take(line.sure)
            .skip(1)
            .map_while(|step| match *step {
                Step::File(class) => Some(self.classes[class].start),
                _ => None,
            })
            .collect()
    }

    /// The mark of `self.name()` in the only class `class` of the file, which
    /// is also what a call on an object of it reaches (0845).
    pub(crate) fn mark_of(&self, class: &str, name: &str) -> Option<String> {
        let index = (*self.named.get(class)?)?;
        self.mark(index, name, false)
    }

    /// By class name, what the body or a method gives a value, or the file
    /// assigns as `Class.name`: a call of it on an object is not surely the
    /// `def` of the name. No entry where several classes have the name, or the
    /// class answers calls in its own way (0845).
    pub(crate) fn object_values(&self) -> HashMap<&'c str, BTreeSet<&'c str>> {
        let mut found = HashMap::new();
        for (&name, &class) in &self.named {
            let Some(class) = class else {
                continue;
            };
            if self.lines.get(class).is_none_or(|line| line.closed) {
                continue;
            }
            let own = &self.classes[class];
            let mut values: BTreeSet<&'c str> =
                own.values.iter().chain(&own.attributes).copied().collect();
            let patched = self.patched.iter().filter(|(of, _)| *of == name);
            values.extend(patched.map(|(_, attribute)| *attribute));
            found.insert(name, values);
        }
        found
    }

    /// What is surely above the class `class`, one line for each in the order in
    /// which Python asks them (0898): `class` and the name for one of the file,
    /// then `base` and the name for an imported one, or `other`. Empty for a
    /// class without bases.
    pub(crate) fn lines_above(&self, class: &str) -> Vec<String> {
        let mut lines = Vec::new();
        let Some(&Some(class)) = self.named.get(class) else {
            return lines;
        };
        let Some(line) = self.lines.get(class) else {
            return lines;
        };
        for step in line.steps.iter().take(line.sure).skip(1) {
            match *step {
                Step::File(index)
                    if self.named.get(self.classes[index].name) == Some(&Some(index)) =>
                {
                    lines.push(format!("class\t{}", self.classes[index].name));
                }
                Step::Imported(base) => {
                    lines.push(format!("base\t{base}"));
                    return lines;
                }
                _ => {
                    lines.push("other".to_string());
                    return lines;
                }
            }
        }
        if line.sure < line.steps.len() {
            lines.push("other".to_string());
        }
        lines
    }

    /// The imported names that some class has as a base beside others (0898).
    pub(crate) fn beside_others(&self) -> BTreeSet<&'c str> {
        self.classes
            .iter()
            .filter(|class| class.bases.len() > 1)
            .flat_map(|class| class.bases.iter().copied())
            .filter(|base| !base.is_empty() && !self.named.contains_key(base))
            .collect()
    }

    /// Whether some class has `name` as a base beside others (0898).
    pub(crate) fn is_beside_others(&self, name: &str) -> bool {
        let mut classes = self.classes.iter();
        classes.any(|class| class.bases.len() > 1 && class.bases.contains(&name))
    }

    /// The mark of `self.name()` in a method of the class `start`, or with
    /// `above` that of `super().name()`. None in doubt.
    pub(super) fn mark(&self, start: usize, name: &str, above: bool) -> Option<String> {
        let line = self.lines.get(start)?;
        // `self.__name` is changed to hold the class name, so no other class has it.
        let private = name.starts_with("__") && !name.ends_with("__");
        if (!above && line.closed) || line.steps.iter().any(|step| self.held(step, name, above)) {
            return None;
        }
        // Which class comes after one with several bases depends on the object.
        let several = self.classes[start].bases.len() > 1;
        let sure = if above && several {
            line.sure.min(2)
        } else {
            line.sure
        };
        for (at, step) in line.steps.iter().take(sure).enumerate() {
            if above && at == 0 {
                continue;
            }
            match *step {
                Step::File(index) => {
                    let class = &self.classes[index];
                    if (private && at > 0) || class.values.contains(name) {
                        return None;
                    }
                    if class.functions.contains(name) {
                        // Two classes of a name share the rows of their methods.
                        let only = self.named.get(class.name) == Some(&Some(index));
                        return only.then(|| format!("{THIS_EVIDENCE}{}.{name}", class.name));
                    }
                }
                Step::Imported(base) => {
                    return (!private).then(|| format!("{SUPER_EVIDENCE}{base}"));
                }
                Step::Unknown => return None,
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use crate::index::languages::python::{extract_calls, read_self_classes};
    use std::path::Path;

    /// The mark of every call of a method `x`, `-` for none.
    fn marks(content: &str) -> Vec<String> {
        extract_calls(Path::new("a.py"), content, &[])
            .unwrap()
            .into_iter()
            .filter(|call| {
                let name = call.callee_name.rsplit('.').next().unwrap_or_default();
                name.trim_start_matches('_') == "x"
            })
            .map(|call| {
                call.evidence
                    .rsplit_once(" #")
                    .map_or("-".to_string(), |(_, mark)| mark.to_string())
            })
            .collect()
    }

    fn check(cases: &[(&str, &str)]) {
        for &(content, expected) in cases {
            assert_eq!(marks(content).join(" "), expected, "{content}");
        }
    }

    #[test]
    fn a_call_on_the_own_object_or_class() {
        check(&[
            (
                "class A:\n def x(self): pass\n def f(self): self.x()\n",
                "this:A.x",
            ),
            (
                "class A:\n def f(me): me.x()\n def x(me): pass\n",
                "this:A.x",
            ),
            (
                "class A:\n def x(self): pass\n @classmethod\n def f(cls): cls.x()\n",
                "this:A.x",
            ),
            (
                "class A:\n def x(cls): pass\n def __new__(cls): cls.x()\n",
                "this:A.x",
            ),
            (
                "class A:\n async def x(self): pass\n async def f(self): await self.x()\n",
                "this:A.x",
            ),
            (
                "class A:\n def x(self, a): pass\n def f(self): self.x(self.x(1)).y()\n",
                "this:A.x this:A.x",
            ),
            (
                "class A:\n def x(self): pass\n def f(self):\n  def g(): self.x()\n  return lambda: [self.x() for i in g]\n",
                "this:A.x this:A.x",
            ),
            (
                "@dataclass\nclass A:\n @functools.lru_cache()\n def x(self): pass\n def f(self): self.x()\n",
                "this:A.x",
            ),
            (
                "class A:\n if y:\n  def x(self): pass\n else:\n  def x(self): pass\n def f(self): self.x()\n",
                "this:A.x",
            ),
            (
                "class O:\n class A:\n  def x(self): pass\n  def f(self): self.x()\n",
                "this:A.x",
            ),
            (
                "def make():\n class A:\n  def x(self): pass\n  def f(self): self.x()\n",
                "this:A.x",
            ),
        ]);
    }

    #[test]
    fn no_link_when_the_object_or_the_name_is_not_sure() {
        let with = |f: &str| format!("class A:\n def x(self): pass\n{f}");
        for f in [
            " @staticmethod\n def f(self): self.x()\n",
            " def f(self):\n  self = other\n  self.x()\n",
            " def f(self):\n  for self in y: self.x()\n",
            " def f(self):\n  def g(self): self.x()\n",
            " def f(self):\n  return lambda self: self.x()\n",
            " def f(self):\n  return lambda: (self := y) and self.x()\n",
            " def f(self):\n  def g():\n   global self\n   self.x()\n",
            " def f(self):\n  return [self.x() for self in y]\n",
            " def f(self):\n  class B:\n   self.x()\n",
            " def f(self):\n  class B:\n   def g(me): self.x()\n",
            " def f(self, a=self.x()): pass\n",
            " @self.x()\n def f(self): pass\n",
            " y = self.x()\n",
            " def f(a, self): self.x()\n",
            " def f(*self): self.x()\n",
            " def f(self): other.x()\n",
            " def f(self): self.a.x()\n",
            " def f(self):\n  def g():\n   nonlocal self\n   self = 1\n  self.x()\n",
        ] {
            assert_eq!(marks(&with(f)), ["-"], "{f}");
        }
        for f in [
            " def g(self): self.x = 1\n",
            " def g(self): self.x, b = c\n",
            " def g(self):\n  def h(): self.x += 1\n",
            " x = other\n",
            " x: Callable\n",
            " __slots__ = ('x',)\n",
            " @property\n def x(self): pass\n",
            " @functools.cached_property\n def x(self): pass\n",
            " @x.setter\n def x(self, v): pass\n",
            " class x: pass\n",
            " def __getattribute__(self, n): pass\n",
        ] {
            let content = with(&format!("{f} def f(self): self.x()\n"));
            assert_eq!(marks(&content), ["-"], "{f}");
        }
        check(&[
            (
                "class A:\n def x(self): pass\n def f(self): self.x()\nA.x = y\n",
                "-",
            ),
            (
                "class A:\n def x(self): pass\n def f(self): self.x()\nclass A:\n pass\n",
                "-",
            ),
            (
                "class M(type):\n def x(cls): pass\n def f(cls): cls.x()\n",
                "-",
            ),
            (
                "class M(abc.ABCMeta):\n def x(cls): pass\n def f(cls): cls.x()\n",
                "-",
            ),
            ("def x(self): pass\ndef f(self): self.x()\n", "-"),
        ]);
    }

    #[test]
    fn the_classes_above() {
        check(&[
            (
                "class B:\n def x(self): pass\nclass A(B):\n def f(self): self.x()\n",
                "this:B.x",
            ),
            (
                "class B:\n def x(self): pass\nclass A(B[int]):\n def f(self): self.x()\n",
                "this:B.x",
            ),
            (
                "from m import B\nclass A(B):\n def f(self): self.x()\n",
                "super:B",
            ),
            (
                "from m import B\nclass A(B):\n def __x(self): self.__x()\n def f(self): super().x()\n",
                "this:A.__x super:B",
            ),
            (
                "import m\nclass A(m.B):\n def f(self): self.x()\n",
                "order:A",
            ),
            (
                "class B:\n def x(self): self.x = 1\nclass A(B):\n def x(self): pass\n def f(self): self.x()\n",
                "-",
            ),
            (
                "class B:\n x = 1\nclass A(B):\n def x(self): pass\n def f(self): self.x()\n",
                "this:A.x",
            ),
            (
                "class B:\n def __x(self): pass\nclass A(B):\n def f(self): self.__x()\n",
                "-",
            ),
            (
                "class A(B):\n def f(self): self.x()\nclass B:\n def x(self): pass\n",
                "order:A",
            ),
        ]);
    }

    #[test]
    fn several_bases() {
        let classes = "class B:\n def y(self): pass\nclass C:\n def x(self): pass\n";
        let own = "class B:\n def x(self): pass\n";
        let call = " def f(self): self.x()\n";
        check(&[
            (&format!("{classes}class A(B, C):\n{call}"), "this:C.x"),
            (&format!("{classes}class A(B, C, D):\n{call}"), "order:A"),
            (&format!("{own}class A(B, D):\n{call}"), "this:B.x"),
            (&format!("{own}class A(D, B):\n{call}"), "order:A"),
            (
                &format!("from m import D\n{own}class A(D, B):\n{call}"),
                "super:D",
            ),
            // A diamond: Python asks `C` before the base of `B`.
            (
                &format!(
                    "class R:\n def x(self): pass\nclass B(R):\n pass\nclass C(R):\n def x(self): pass\nclass A(B, C):\n{call}"
                ),
                "order:A",
            ),
            (
                &format!("{classes}class A(B, C):\n def f(self): super().x()\n"),
                "above",
            ),
            (
                &format!("{own}class A(B, D):\n def f(self): super().x()\n"),
                "this:B.x",
            ),
        ]);
    }

    #[test]
    fn super_starts_above_the_class() {
        let base = "class B:\n def x(self): pass\n";
        let sub = |f: &str| format!("{base}class A(B):\n def x(self):\n{f}");
        check(&[
            (&sub("  super().x()\n"), "this:B.x"),
            (&sub("  super(A, self).x()\n"), "this:B.x"),
            (&sub("  def g(): super(A, self).x()\n"), "this:B.x"),
            (&sub("  def g(): super().x()\n"), "above"),
            (&sub("  return lambda: super().x()\n"), "above"),
            (&sub("  super(B, self).x()\n"), "above"),
            (&sub("  super(A, other).x()\n"), "above"),
            ("class A:\n def x(self): super().x()\n", "above"),
            ("class A(lib.B):\n def x(self): super().x()\n", "above"),
            ("def f(): super().x()\n", "above"),
            (
                &format!("{base}class A(B):\n def f(self):\n  self.x = 1\n  super().x()\n"),
                "this:B.x",
            ),
        ]);
    }

    /// The order of Python is asked where the file alone does not say it (0906).
    #[test]
    fn the_mark_of_the_order() {
        let mixed = "from m import B\nclass A(B, C):\n";
        let call = " def f(self): self.x()\n";
        check(&[
            (&format!("{mixed}{call}"), "super:B"),
            (&format!("class A(B, C):\n{call}"), "order:A"),
            (&format!("{mixed} def x(self): pass\n{call}"), "this:A.x"),
            (&format!("{mixed} x = 1\n{call}"), "-"),
            (&format!("{mixed} def g(self): self.x = 1\n{call}"), "-"),
            (&format!("{mixed}{call}A.x = 1\n"), "-"),
            (&format!("{mixed} def f(self): self.__x()\n"), "-"),
            (
                &format!("{mixed} def __getattribute__(self, n): pass\n{call}"),
                "-",
            ),
            ("def g():\n class A(B, C):\n  def f(self): self.x()\n", "-"),
        ]);
        // Two classes of the name: only what the file says, without the order.
        let twice = format!("{mixed}{call}class A:\n pass\n");
        let evidence = extract_calls(Path::new("a.py"), &twice, &[]).unwrap();
        assert_eq!(evidence[0].evidence, "method_call:self.x() #super:B");
        let mark = marks(&format!("{mixed}{call}"));
        assert_eq!(mark, ["super:B"]);
        let evidence = extract_calls(Path::new("a.py"), &format!("{mixed}{call}"), &[]).unwrap();
        assert_eq!(
            evidence[0].evidence,
            "method_call:self.x() #order:A #super:B"
        );
    }

    /// The bases of each class as written, for the resolver (0906).
    #[test]
    fn the_bases_as_written() {
        let content = "import lib\nimport pkg.sub\nfrom m import Taken\n\
             class Own:\n pass\n\
             class A(Own, Taken[int], lib.Base, lib.Base[int], ABC, object, Exception):\n pass\n\
             class B(pkg.sub.Base, mix(Own), Gone, Later):\n pass\n\
             class Later(metaclass=Meta):\n pass\n\
             class C:\n def __getattribute__(self, n): pass\n\
             def f():\n class Inner(Own):\n  pass\n\
             class Twice(Own):\n pass\n\
             class Twice(Own):\n pass\n";
        let read = read_self_classes(content).unwrap();
        let mut rows: Vec<String> = read
            .written_rows()
            .iter()
            .map(|(name, lines)| format!("{name}={}", lines.join(",")))
            .collect();
        rows.sort();
        assert_eq!(
            rows,
            [
                // `ABC` without an import of it is no name of Python's own.
                "A=class\tOwn,base\tTaken,through\tlib.Base,through\tlib.Base,other,outside\tException",
                "B=other,other,other,other",
                "C=closed",
                "Later=closed",
                "Own=",
            ]
        );
    }

    /// A base whose name the file also binds to something else is not followed.
    #[test]
    fn a_base_that_is_bound_twice() {
        let kit = "class A(B):\n def f(self): on(self.x)\n";
        let base = "class B:\n def x(self): pass\n";
        for (content, expected) in [
            (format!("{base}{kit}"), &["this:B.x"][..]),
            (format!("from m import B\n{kit}"), &["order:A #super:B"]),
            (format!("from m import B\nB.x = 1\n{kit}"), &[]),
            // The mark of the order alone: the resolver finds the base unsure.
            (format!("{base}def g(B): pass\n{kit}"), &["order:A"]),
            (format!("{base}def g():\n from m import B\n{kit}"), &["order:A"]),
            (format!("from m import B\ndef g(B): pass\n{kit}"), &["order:A"]),
            (format!("from m import B\ndef g():\n from n import B\n{kit}"), &["order:A"]),
            (
                "def g():\n class B:\n  def x(self): pass\n class A(B):\n  def f(self): on(self.x)\n"
                    .to_string(),
                &["this:B.x"],
            ),
        ] {
            assert_eq!(handed(&content), expected, "{content}");
        }
    }

    /// The mark of every `x` that is handed on without a call.
    fn handed(content: &str) -> Vec<String> {
        extract_calls(Path::new("a.py"), content, &[])
            .unwrap()
            .into_iter()
            .filter_map(|call| {
                let used = call.evidence.strip_prefix("value:")?;
                let (text, mark) = used.split_once(" #")?;
                text.ends_with(".x").then(|| mark.to_string())
            })
            .collect()
    }

    #[test]
    fn a_method_handed_over() {
        let method = |f: &str| format!("class A:\n def x(self): pass\n def f(self, h):\n  {f}\n");
        for f in [
            "Thread(target=self.x)",
            "on(self.x)",
            "h = self.x",
            "h += self.x",
            "return self.x",
            "yield self.x",
            "return await self.x",
            "return [self.x]",
            "return (self.x, 1)",
            "return {self.x}",
            "return {'k': self.x}",
            "h(self.x or h)",
            "h(self.x if h else h)",
            "return self.x == h",
            "return lambda: self.x",
            "if (g := self.x): pass",
        ] {
            assert_eq!(handed(&method(f)), ["this:A.x"], "{f}");
        }
        for f in [
            "self.x()",
            "await self.x",
            "self.x.y = 1",
            "return self.x.y",
            "return self.x[0]",
            "self.x[0] = h",
            "del self.x",
            "del self.x, h",
            "if self.x: pass",
            "return not self.x",
            "for i in self.x: pass",
            "return h.x",
            "self = h; on(self.x)",
        ] {
            assert_eq!(handed(&method(f)), Vec::<String>::new(), "{f}");
        }
        // A name that holds a value, a property and no method around.
        for content in [
            "class A:\n def x(self): pass\n def f(self):\n  self.x = 1\n  on(self.x)\n",
            "class A:\n @property\n def x(self): pass\n def f(self): on(self.x)\n",
            "class A:\n def x(self): pass\n @on(self.x)\n def f(self, a=self.x): pass\n",
            "class A:\n def f(self): on(self.x)\n",
            "class A:\n def x(self): pass\n @staticmethod\n def f(self): on(self.x)\n",
            "def f(self): on(self.x)\n",
        ] {
            assert_eq!(handed(content), Vec::<String>::new(), "{content}");
        }
        let above = "class B:\n def x(self): pass\nclass A(B):\n def x(self): on(super().x)\n";
        assert_eq!(handed(above), ["this:B.x"]);
        let unknown = "class A(lib.B):\n def x(self): on(super().x)\n";
        assert_eq!(handed(unknown), Vec::<String>::new());
        let imported = "from m import B\nclass A(B):\n def f(self): on(self.x)\n";
        assert_eq!(handed(imported), ["order:A #super:B"]);
    }

    /// Many calls in one long class stay quick to read.
    #[test]
    fn many_calls() {
        let mut content = String::from("class A:\n def x(self): pass\n def f(self):\n");
        for _ in 0..10_000 {
            content.push_str("  self.x()\n");
        }
        assert_eq!(marks(&content), vec!["this:A.x"; 10_000]);
    }
}
