//! Which method `this.name` and `super.name` mean (0816).
//!
//! Only the parse knows the class around the code, so it decides here and says
//! so with a mark at the end of the evidence, see [`THIS_EVIDENCE`] and
//! [`SUPER_EVIDENCE`]. Without a mark the call stays as it was.

use crate::index::call_facts::loaded;
use crate::index::call_graph::{
    INIT_BASE_EVIDENCE, INIT_EVIDENCE, MADE_EVIDENCE, SUPER_EVIDENCE, THIS_EVIDENCE,
};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

use super::calls::pattern_names;
use super::common::{ScriptMethods, function_value, is_function, prototype_writes};

/// How many classes are followed above the one around the code.
const MAX_STEPS: usize = 5;

/// What a class declaration says of its members.
struct Class<'c> {
    name: &'c str,
    /// The byte where the declaration starts.
    start: usize,
    /// The id of the block or file that declares it.
    scope: usize,
    /// The name after `extends`, when it is a plain one.
    base: Option<&'c str>,
    /// Each with whether it is static: what has a function, and so a row.
    functions: HashSet<(&'c str, bool)>,
    /// Fields without a function: the name is taken, also from a base class.
    values: HashSet<(&'c str, bool)>,
    /// Its prototype gets names that the text does not say (0900): no class
    /// above it is asked for an object of it.
    replaced: bool,
    /// It declares a `constructor` with a body (0822).
    constructor: bool,
    /// `declare class`, which runs no code of the project.
    ambient: bool,
}

/// The classes of a file, read once.
#[derive(Default)]
pub(super) struct Classes<'c> {
    /// The id of the file's node.
    root: usize,
    /// By the id of the declaration.
    all: HashMap<usize, Class<'c>>,
    /// The id of each declaration by the byte where it starts.
    starts: HashMap<usize, usize>,
    /// The class that a scope declares under a name; `None` when the name is, or
    /// can be, something else there.
    declared: HashMap<(usize, &'c str), Option<usize>>,
    /// The scope around each scope.
    outer: HashMap<usize, usize>,
    /// What 0815 writes on an owner: owner, name and whether it is static.
    written: HashSet<(&'c str, &'c str, bool)>,
    /// How often the file binds each name, in any scope and in any way, see
    /// [`bound_names`].
    bound: HashMap<&'c str, usize>,
}

/// What `this` is in some code.
#[derive(Clone, Copy)]
enum Owner<'c> {
    /// Of the class declaration with this id.
    Class(usize),
    /// Of a method that 0815 reads, by the name of its owner.
    Written(&'c str),
}

fn text<'c>(node: Node, content: &'c str) -> &'c str {
    node.utf8_text(content.as_bytes()).unwrap_or_default()
}

fn has_child(node: Node, kinds: &[&str]) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .any(|child| kinds.contains(&child.kind()))
}

/// The class of the member at `above[at]`, after which comes its body.
fn class_of<'c>(above: &[Node], at: usize, statics: bool) -> Option<(Owner<'c>, bool)> {
    let [.., class, body] = above.get(..at)? else {
        return None;
    };
    (body.kind() == "class_body").then(|| (Owner::Class(class.id()), statics))
}

/// Whose `this` the code at `node` has, and whether that is the class itself.
/// `above` holds the nodes above `node`, the root first. An arrow function has
/// the `this` of what is around it, a `function` has its own.
fn this_of<'t, 'c>(
    node: Node<'t>,
    above: &[Node<'t>],
    written: &ScriptMethods<'c>,
) -> Option<(Owner<'c>, bool)> {
    let mut child = node;
    for (at, &around) in above.iter().enumerate().rev() {
        let kind = around.kind();
        if kind != "arrow_function"
            && let Some(method) = written.methods.get(&around.id())
        {
            return Some((Owner::Written(method.owner), method.is_static));
        }
        match kind {
            "function_declaration"
            | "function_expression"
            | "generator_function"
            | "generator_function_declaration" => return None,
            // Not in its computed name, which the class body runs.
            "method_definition" if around.child_by_field_name("name") != Some(child) => {
                return class_of(above, at, has_child(around, &["static"]));
            }
            "public_field_definition" if around.child_by_field_name("value") == Some(child) => {
                return class_of(above, at, has_child(around, &["static"]));
            }
            "class_static_block" => return class_of(above, at, true),
            "class"
            | "class_declaration"
            | "abstract_class_declaration"
            | "internal_module"
            | "module" => return None,
            _ => {}
        }
        child = around;
    }
    None
}

impl<'c> Classes<'c> {
    pub(super) fn read(root: Node, content: &'c str, written: &ScriptMethods<'c>) -> Self {
        let mut read = Self {
            root: root.id(),
            ..Self::default()
        };
        // A call on a typed parameter needs no `this` and no `new` (0847).
        if !["this", "super", "new", "extends", "static"]
            .iter()
            .any(|word| content.contains(word))
        {
            return read;
        }
        // Without recursion: a generated file can nest deeper than the stack.
        let mut cursor = root.walk();
        let mut nodes = vec![(root, root.id())];
        let mut names = Vec::new();
        while let Some((node, mut scope)) = nodes.pop() {
            bound_names(node, content, &mut names);
            for name in names.drain(..) {
                *read.bound.entry(name).or_default() += 1;
            }
            match node.kind() {
                "statement_block" | "switch_body" => read.open(node.id(), &mut scope),
                kind if is_function(kind) => {
                    read.open(node.id(), &mut scope);
                    read.parameters(node, scope, content);
                }
                "class_declaration" | "abstract_class_declaration" => {
                    read.class(node, scope, content);
                }
                "variable_declarator" => read.variable(node, scope, content),
                _ => {}
            }
            nodes.extend(node.named_children(&mut cursor).map(|child| (child, scope)));
        }
        for method in written.methods.values() {
            let member = (method.name, method.is_static);
            read.written.insert((method.owner, member.0, member.1));
            if let Some(&Some(id)) = read.declared.get(&(read.root, method.owner))
                && let Some(class) = read.all.get_mut(&id)
            {
                class.functions.insert(member);
            }
        }
        // A name on the prototype stops the search above the class, as a
        // field does (0900).
        for (owner, names) in prototype_writes(root, content) {
            if let Some(&Some(id)) = read.declared.get(&(read.root, owner))
                && let Some(class) = read.all.get_mut(&id)
            {
                match names {
                    Some(names) => class
                        .values
                        .extend(names.into_iter().map(|name| (name, false))),
                    None => class.replaced = true,
                }
            }
        }
        read
    }

    fn open(&mut self, id: usize, scope: &mut usize) {
        self.outer.insert(id, *scope);
        *scope = id;
    }

    /// A parameter of a name is no class of that name.
    fn parameters(&mut self, function: Node, scope: usize, content: &'c str) {
        let mut names = Vec::new();
        if let Some(parameter) = function.child_by_field_name("parameter") {
            pattern_names(parameter, content, &mut names);
        }
        if let Some(list) = function.child_by_field_name("parameters") {
            let mut cursor = list.walk();
            for parameter in list.named_children(&mut cursor) {
                if let Some(pattern) = parameter.child_by_field_name("pattern") {
                    pattern_names(pattern, content, &mut names);
                }
            }
        }
        for name in names {
            self.declared.insert((scope, name), None);
        }
    }

    /// A variable of a name is no class of that name, unless it is loaded from a
    /// module, which the resolver follows.
    fn variable(&mut self, declarator: Node, scope: usize, content: &'c str) {
        let value = declarator.child_by_field_name("value");
        if value.and_then(|value| loaded(value, content)).is_some() {
            return;
        }
        if let Some(name) = declarator.child_by_field_name("name") {
            let mut names = Vec::new();
            pattern_names(name, content, &mut names);
            for name in names {
                self.declared.insert((scope, name), None);
            }
        }
    }

    fn class(&mut self, node: Node, scope: usize, content: &'c str) {
        let (Some(name), Some(body)) = (
            node.child_by_field_name("name"),
            node.child_by_field_name("body"),
        ) else {
            return;
        };
        let mut class = Class {
            name: text(name, content),
            start: node.start_byte(),
            scope,
            base: None,
            functions: HashSet::new(),
            values: HashSet::new(),
            replaced: false,
            constructor: false,
            ambient: node
                .parent()
                .is_some_and(|parent| parent.kind() == "ambient_declaration"),
        };
        let mut cursor = node.walk();
        for heritage in node.named_children(&mut cursor) {
            if heritage.kind() != "class_heritage" {
                continue;
            }
            let mut cursor = heritage.walk();
            for clause in heritage.named_children(&mut cursor) {
                if clause.kind() == "extends_clause" {
                    let value = clause.child_by_field_name("value");
                    let value = value.filter(|value| value.kind() == "identifier");
                    class.base = value.map(|value| text(value, content));
                }
            }
        }
        let mut cursor = body.walk();
        for member in body.named_children(&mut cursor) {
            let Some(name) = member.child_by_field_name("name") else {
                continue;
            };
            let name = text(name, content);
            let statics = has_child(member, &["static"]);
            match member.kind() {
                // Also `'constructor'() {}`.
                "method_definition" if name.trim_matches(['"', '\'']) == "constructor" => {
                    class.constructor = true;
                    // `constructor(private save: F)` makes a field.
                    let Some(list) = member.child_by_field_name("parameters") else {
                        continue;
                    };
                    let mut cursor = list.walk();
                    for parameter in list.named_children(&mut cursor) {
                        if has_child(parameter, &["accessibility_modifier", "readonly"])
                            && let Some(pattern) = parameter.child_by_field_name("pattern")
                        {
                            class.values.insert((text(pattern, content), false));
                        }
                    }
                }
                "method_definition" | "method_signature" | "abstract_method_signature" => {
                    class.functions.insert((name, statics));
                }
                "public_field_definition" => {
                    let value = member.child_by_field_name("value");
                    if value.and_then(function_value).is_some() {
                        class.functions.insert((name, statics));
                    } else {
                        class.values.insert((name, statics));
                    }
                }
                _ => {}
            }
        }
        self.declared
            .entry((scope, class.name))
            .and_modify(|other| *other = None)
            .or_insert(Some(node.id()));
        self.starts.insert(class.start, node.id());
        self.all.insert(node.id(), class);
    }

    /// What `name` means as a class in `scope`: `None` when no scope of the file
    /// declares it.
    fn local(&self, mut scope: usize, name: &str) -> Option<Option<usize>> {
        loop {
            if let Some(&found) = self.declared.get(&(scope, name)) {
                return Some(found);
            }
            scope = *self.outer.get(&scope)?;
        }
    }

    /// Whether the file binds `name` to more than one thing. Which of them code
    /// means is not asked: then no constructor and no base class is linked by that
    /// name (0822).
    fn several(&self, name: &str) -> bool {
        self.bound.get(name).is_some_and(|&count| count > 1)
    }

    /// The mark for the constructor that the class with the id `id` runs, or
    /// with `above` the one that its `super(..)` runs (0822).
    fn constructor(&self, mut id: usize, mut above: bool) -> Option<String> {
        for _ in 0..=MAX_STEPS {
            let class = self.all.get(&id)?;
            if !above {
                if class.ambient {
                    return None;
                }
                if class.constructor {
                    return (!self.several(class.name))
                        .then(|| format!("{INIT_EVIDENCE}{}.constructor", class.name));
                }
            }
            above = false;
            let base = class.base.filter(|base| !self.several(base))?;
            match self.local(class.scope, base) {
                Some(Some(next)) => id = next,
                Some(None) => return None,
                None => return Some(format!("{INIT_BASE_EVIDENCE}{base}")),
            }
        }
        None
    }

    /// The mark of `new name()` below the nodes `above`, when the file declares
    /// the class `name` there.
    pub(super) fn constructed(&self, name: &str, above: &[Node]) -> Option<String> {
        if self.several(name) {
            return None;
        }
        let mut scope = above
            .iter()
            .rev()
            .map(Node::id)
            .find(|id| self.outer.contains_key(id))
            .unwrap_or(self.root);
        loop {
            if let Some(&found) = self.declared.get(&(scope, name)) {
                let init = self.constructor(found?, false);
                let class = self.all.get(&found?)?;
                let own = init
                    .as_deref()
                    .is_some_and(|mark| mark.starts_with(INIT_EVIDENCE));
                if own || class.constructor || class.ambient {
                    return init;
                }
                // The class itself, as the file has no constructor for it (0899).
                let base = init.unwrap_or_default();
                return Some(format!("{MADE_EVIDENCE}{}{base}", class.name));
            }
            scope = *self.outer.get(&scope)?;
        }
    }

    /// The mark of `super(..)` at `call`.
    pub(super) fn super_constructed<'t>(
        &self,
        call: Node<'t>,
        above: &[Node<'t>],
        written: &ScriptMethods<'c>,
    ) -> Option<String> {
        match this_of(call, above, written)? {
            (Owner::Class(id), false) => self.constructor(id, true),
            _ => None,
        }
    }

    /// The mark of `this.name` in the class that is declared at the byte `at`,
    /// which is also what a call on an object of it reaches (0845).
    pub(super) fn mark_of(&self, at: usize, name: &str) -> Option<String> {
        let &id = self.starts.get(&at)?;
        self.mark(Owner::Class(id), false, name, false)
    }

    /// Where the classes of the file start that are above the class declared at
    /// the byte `at`, the nearest first, up to the first that is not of the file
    /// (0847).
    pub(super) fn above(&self, at: usize) -> Vec<usize> {
        let mut found = Vec::new();
        let mut class = self.starts.get(&at).and_then(|id| self.all.get(id));
        while let Some(one) = class
            && found.len() < MAX_STEPS
        {
            class = one
                .base
                .filter(|base| !self.several(base))
                .and_then(|base| self.local(one.scope, base).flatten())
                .and_then(|id| self.all.get(&id))
                .filter(|base| base.start != at && !found.contains(&base.start));
            found.extend(class.map(|base| base.start));
        }
        found
    }

    /// Whether the class declared at the byte `at` has a function `name` for
    /// itself and none for its objects (0845).
    pub(super) fn static_only(&self, at: usize, name: &str) -> bool {
        let class = self.starts.get(&at).and_then(|id| self.all.get(id));
        // `functions` also holds `Kit.name = function ..` (0815).
        class.is_some_and(|class| {
            class.functions.contains(&(name, true)) && !class.functions.contains(&(name, false))
        })
    }

    /// The mark for the member `name` of `this`, or of `super`.
    fn mark(&self, owner: Owner, statics: bool, name: &str, is_super: bool) -> Option<String> {
        let id = match owner {
            Owner::Class(id) => id,
            // `super` in an object is not that of a class.
            Owner::Written(_) if is_super => return None,
            Owner::Written(owner) => match self.declared.get(&(self.root, owner)) {
                Some(&Some(id)) => id,
                _ => {
                    return self
                        .written
                        .contains(&(owner, name, statics))
                        .then(|| format!("{THIS_EVIDENCE}{owner}.{name}"));
                }
            },
        };
        let mut class = self.all.get(&id)?;
        let mut seen = vec![id];
        for step in 0..=MAX_STEPS {
            // `super` starts one class up.
            if step > 0 || !is_super {
                if class.functions.contains(&(name, statics)) {
                    return Some(format!("{THIS_EVIDENCE}{}.{name}", class.name));
                }
                // A private name is of its own class only.
                if name.starts_with('#')
                    || (class.replaced && !statics)
                    || class.values.contains(&(name, statics))
                {
                    return None;
                }
            }
            let base = class.base.filter(|base| !self.several(base))?;
            match self.local(class.scope, base) {
                Some(Some(next)) if !seen.contains(&next) => {
                    seen.push(next);
                    class = self.all.get(&next)?;
                }
                Some(_) => return None,
                None => return Some(format!("{SUPER_EVIDENCE}{base}")),
            }
        }
        None
    }

    /// For the `member_expression` `this.name` or `super.name` with a known
    /// method: that text and its mark. `at` is the call of it, or `member`
    /// itself, and `above` holds the nodes above `at`.
    pub(super) fn marked<'t>(
        &self,
        member: Node<'t>,
        at: Node<'t>,
        above: &[Node<'t>],
        written: &ScriptMethods<'c>,
        content: &str,
    ) -> Option<(String, String)> {
        if member.kind() != "member_expression" {
            return None;
        }
        let object = member.child_by_field_name("object")?.kind();
        if !matches!(object, "this" | "super") {
            return None;
        }
        let property = member.child_by_field_name("property")?;
        let name = property.utf8_text(content.as_bytes()).ok()?;
        let (owner, statics) = this_of(at, above, written)?;
        let mark = self.mark(owner, statics, name, object == "super")?;
        Some((format!("{object}.{name}"), mark))
    }
}

/// The names that `node` itself binds to a value, whatever the scope: what it
/// declares, takes as a parameter, imports or assigns.
fn bound_names<'c>(node: Node, content: &'c str, names: &mut Vec<&'c str>) {
    let field = |name: &str| node.child_by_field_name(name);
    let pattern = match node.kind() {
        "class_declaration"
        | "abstract_class_declaration"
        | "class"
        | "enum_declaration"
        | "internal_module"
        | "module"
        | "function_declaration"
        | "generator_function_declaration"
        | "function_expression"
        | "generator_function" => {
            // `namespace a.b` and `module "a"` have no plain name.
            names.extend(
                field("name")
                    .filter(|name| matches!(name.kind(), "identifier" | "type_identifier"))
                    .map(|name| text(name, content)),
            );
            return;
        }
        "import_clause" | "namespace_import" | "import_alias" | "import_require_clause" => {
            let mut cursor = node.walk();
            // The first name: `K` of `import K = a.b`.
            let first = node
                .named_children(&mut cursor)
                .find(|child| child.kind() == "identifier");
            names.extend(first.map(|name| text(name, content)));
            return;
        }
        "import_specifier" => field("alias").or_else(|| field("name")),
        "variable_declarator" => field("name"),
        // `K => 1`, and `catch (K)`.
        "arrow_function" | "catch_clause" => field("parameter"),
        "required_parameter" | "optional_parameter" => field("pattern").or_else(|| field("name")),
        "for_in_statement" | "assignment_expression" | "augmented_assignment_expression" => {
            field("left")
        }
        "update_expression" => field("argument"),
        _ => None,
    };
    if let Some(pattern) = pattern {
        pattern_names(pattern, content, names);
    }
}

/// The callee of `x.#name`, whose private name the usual reading leaves out.
pub(super) fn private_callee(member: Node, content: &str) -> Option<String> {
    let property = member.child_by_field_name("property")?;
    if property.kind() != "private_property_identifier" {
        return None;
    }
    let object = member.child_by_field_name("object")?;
    let object = object.utf8_text(content.as_bytes()).ok()?;
    let simple = object
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '.'));
    let object = if simple { object } else { "?" };
    let name = property.utf8_text(content.as_bytes()).ok()?;
    Some(format!("{object}.{name}"))
}

/// Whether `member` is the function of `member.bind(..)`, `.call(..)` or
/// `.apply(..)`.
pub(super) fn is_bound<'t>(member: Node<'t>, above: &[Node<'t>], content: &str) -> bool {
    let [.., call, parent] = above else {
        return false;
    };
    parent.kind() == "member_expression"
        && parent.child_by_field_name("object") == Some(member)
        && parent
            .child_by_field_name("property")
            .is_some_and(|property| matches!(text(property, content), "bind" | "call" | "apply"))
        && call.kind() == "call_expression"
        && call.child_by_field_name("function") == Some(*parent)
}

#[cfg(test)]
mod tests {
    use crate::index::languages::parse_symbols;
    use crate::index::languages::typescript::extract_calls;
    use std::path::Path;

    /// `caller evidence` of each use of `this` or `super` that has a mark, the
    /// evidence with its mark.
    fn marks(content: &str) -> Vec<String> {
        extract_calls(Path::new("a.ts"), content, &[])
            .unwrap()
            .into_iter()
            .filter(|e| e.evidence.contains(" #this:") || e.evidence.contains(" #super:"))
            .map(|e| format!("{} {}", e.caller_name, e.evidence))
            .collect()
    }

    fn check(cases: &[(&str, &[&str])]) {
        for &(content, expected) in cases {
            assert_eq!(marks(content), expected, "{content}");
        }
    }

    #[test]
    fn this_is_that_of_the_class_around() {
        check(&[
            (
                "class A { foo() { this.bar(); } bar() {} }",
                &["foo method_call:this.bar() #this:A.bar"],
            ),
            (
                "class A { constructor() { this.bar(); } get v() { return this.bar(); } bar() {} }",
                &[
                    "constructor method_call:this.bar() #this:A.bar",
                    "v method_call:this.bar() #this:A.bar",
                ],
            ),
            // A field value, and an arrow function in a method.
            (
                "class A { x = this.bar(); bar() {} }",
                &["<module> method_call:this.bar() #this:A.bar"],
            ),
            (
                "class A { foo() { [1].map(() => this.bar()); } bar() {} }",
                &["<arrow> method_call:this.bar() #this:A.bar"],
            ),
            // A `function` has its own `this`, and so has an object's method.
            (
                "class A { foo() { function f() { this.bar(); } } bar() {} }",
                &[],
            ),
            (
                "class A { foo() { run(function () { this.bar(); }); } bar() {} }",
                &[],
            ),
            (
                "class A { foo() { return { g() { this.bar(); } }; } bar() {} }",
                &[],
            ),
            ("const o = { a() {}, b() { this.a(); } };", &[]),
            // A class in a class.
            (
                "class A { a() {} foo() { class B { b() { this.a(); this.b(); } } } }",
                &["b method_call:this.b() #this:B.b"],
            ),
            // The rows of a class expression have no owner.
            ("const B = class { a() { this.b(); } b() {} };", &[]),
            (
                "class A { b() {} m() { const C = class { a() { this.b(); } }; } }",
                &[],
            ),
        ]);
        // Broken code gives no error.
        marks("class A { foo() { this.bar( } bar() {");
        marks("class A extends { m() { super.; this. } }");
    }

    #[test]
    fn a_static_method_has_the_class_as_this() {
        check(&[
            (
                "class A { static s() { this.t(); this.i(); } static t() {} i() {} }",
                &["s method_call:this.t() #this:A.t"],
            ),
            ("class A { i() { this.t(); } static t() {} }", &[]),
            (
                "class A { static { this.t(); } static x = this.t(); static t() {} }",
                &[
                    "<module> method_call:this.t() #this:A.t",
                    "<module> method_call:this.t() #this:A.t",
                ],
            ),
            (
                "class A { static t() {} t() {} i() { this.t(); } static s() { this.t(); } }",
                &[
                    "i method_call:this.t() #this:A.t",
                    "s method_call:this.t() #this:A.t",
                ],
            ),
        ]);
    }

    #[test]
    fn accessors_private_names_and_fields() {
        check(&[
            (
                "class A { get v() { return 1; } set v(x) {} m() { this.v(); } }",
                &["m method_call:this.v() #this:A.v"],
            ),
            (
                "class A { #p() { this.q(); } q = () => this.#p(); }",
                &[
                    "#p method_call:this.q() #this:A.q",
                    "<arrow> method_call:this.#p() #this:A.#p",
                ],
            ),
            (
                "class B { #p() {} } class A extends B { m() { this.#p(); } }",
                &[],
            ),
            // A field without a function takes the name, also from a base class.
            (
                "class B { f() {} g() {} } class A extends B { f: any; \
                 constructor(private g: any) { super(); } m() { this.f(); this.g(); } }",
                &[],
            ),
        ]);
    }

    #[test]
    fn a_base_class_of_the_file_or_of_an_import() {
        check(&[
            (
                "class A { a() {} } class B extends A {} \
                 class C extends B { m() { this.a(); super.a(); } }",
                &[
                    "m method_call:this.a() #this:A.a",
                    "m method_call:super.a() #this:A.a",
                ],
            ),
            (
                "class A { a() {} } class C extends A { a() { super.a(); this.a(); } }",
                &[
                    "a method_call:super.a() #this:A.a",
                    "a method_call:this.a() #this:C.a",
                ],
            ),
            (
                "import B from './b'; class C extends B { m() { this.a(); super.z(); } }",
                &[
                    "m method_call:this.a() #super:B",
                    "m method_call:super.z() #super:B",
                ],
            ),
            (
                "const B = require('./b'); class C extends B { m() { this.a(); } }",
                &["m method_call:this.a() #super:B"],
            ),
            // Cycles end.
            (
                "class A extends B { m() { this.z(); } } class B extends A {}",
                &[],
            ),
            ("class A extends A { m() { this.z(); super.m(); } }", &[]),
            // No plain name of a class.
            (
                "class A extends React.Component { m() { this.setState(); } }",
                &[],
            ),
            ("class A extends mix(B) { m() { this.a(); } }", &[]),
            (
                "const B = mix(); class A extends B { m() { this.a(); } }",
                &[],
            ),
            (
                "class B { a() {} } function f() { const B = require('./b'); \
                 class A extends B { m() { this.a(); super.a(); } } }",
                &[],
            ),
            (
                "class B { a() {} } function f() { function B() {} \
                 class A extends B { m() { this.a(); super.a(); } } }",
                &[],
            ),
            (
                "function f(B) { class A extends B { m() { this.a(); } } }",
                &[],
            ),
        ]);
    }

    #[test]
    fn a_prototype_method_has_the_this_of_its_owner() {
        check(&[
            (
                "function L() {}\n\
                 L.prototype.a = function () { this.b(); this.of(); };\n\
                 L.prototype.b = function () {};\n\
                 L.of = function () { this.to(); this.b(); };\n\
                 L.to = function () {};\n\
                 L.prototype.c = () => this.b();\n",
                &[
                    "L.a method_call:this.b() #this:L.b",
                    "L.of method_call:this.to() #this:L.to",
                ],
            ),
            (
                "function L() {}\n\
                 L.prototype = { a() { this.b(); }, b: function () {} };\n",
                &["L.a method_call:this.b() #this:L.b"],
            ),
            (
                "class C { push() {} }\n\
                 C.prototype.add = function () { this.push(); };\n\
                 class D extends C { m() { this.add(); } }\n",
                &[
                    "C.add method_call:this.push() #this:C.push",
                    "m method_call:this.add() #this:C.add",
                ],
            ),
        ]);
    }

    #[test]
    fn a_method_as_a_value() {
        check(&[(
            "class A { n = 1; m() { on('x', this.h); this.h.bind(this); \
             on(this.n); on(this.none); } h() {} }",
            &["m value:this.h #this:A.h", "m value:this.h #this:A.h"],
        )]);
    }

    #[test]
    fn a_construction_of_a_class_of_the_file_is_marked() {
        let content = "class A { constructor() {} } class B extends A {} \
             class C extends A { constructor() { super(); } } \
             import D from './d'; class E extends D { constructor() { super(); } } \
             class F {} function f() { new A(); new B(); new F(); new G(); }";
        let found: Vec<String> = extract_calls(Path::new("a.ts"), content, &[])
            .unwrap()
            .into_iter()
            .filter(|e| e.evidence.contains(" #init"))
            .map(|e| e.evidence)
            .collect();
        assert_eq!(
            found,
            [
                "dynamic:super #init:A.constructor",
                "dynamic:super #initbase:D",
                "new_expr:new A() #init:A.constructor",
                "new_expr:new B() #init:A.constructor",
            ]
        );
    }

    /// Whatever else the file calls `K`, and wherever: no constructor by that name.
    #[test]
    fn a_class_name_that_is_bound_twice_marks_nothing() {
        let class = "class K { constructor() {} } ";
        let uses = "class M extends K { constructor() { super(); } } new K(); new M();";
        let marks = |content: &str| {
            extract_calls(Path::new("a.ts"), content, &[])
                .unwrap()
                .iter()
                .filter(|e| e.evidence.contains(" #init:K."))
                .count()
        };
        assert_eq!(marks(&format!("{class}{uses}")), 2);
        for other in [
            "function f() { const K = require('./k'); }",
            "function f() { if (x) { var K = make(); } }",
            "function f() { function K() {} }",
            "function f() { class K {} }",
            "function f() { enum K { A } }",
            "function f(K) {}",
            "function f({ a: K }) {}",
            "function f(...K) {}",
            "const f = K => 1;",
            "const f = (K = 1) => 1;",
            "const f = function K() {};",
            "const f = class K {};",
            "class L { m(K) {} }",
            "class L { constructor(private K: any) {} }",
            "for (const K of x) {}",
            "for (var K in x) {}",
            "for (let K = 0; K < 1; K++) {}",
            "try {} catch (K) {}",
            "try {} catch ({ K }) {}",
            "namespace K { export const a = 1; }",
            "namespace N { import K = O.K; }",
            "const { K } = x;",
            "const [K] = x;",
            "K = x;",
            "[K] = x;",
            "({ K } = x);",
            "for (K of x) {}",
            "K++;",
            "import K from './k';",
            "import { K } from './k';",
            "import { a as K } from './k';",
            "import * as K from './k';",
        ] {
            assert_eq!(marks(&format!("{class}{other}; {uses}")), 0, "{other}");
        }
        // These bind nothing else.
        for same in [
            "export { K };",
            "interface K { a: number }",
            "x.K = K; f(K); const o = { K: 1 };",
            "import { K as a } from './k';",
            "K.a = 1;",
        ] {
            assert_eq!(marks(&format!("{class}{same} {uses}")), 2, "{same}");
        }
    }

    #[test]
    fn a_private_name_has_a_row() {
        let content = "export class A { #m() {} #x = () => 1; open() {} }";
        let rows: Vec<(String, bool)> = parse_symbols(Path::new("a.ts"), content)
            .unwrap()
            .unwrap()
            .into_iter()
            .filter_map(|s| s.qualified_name.map(|name| (name, s.is_public)))
            .collect();
        for (name, public) in [("A.#m", false), ("A.#x", false), ("A.open", true)] {
            assert!(
                rows.contains(&(name.to_string(), public)),
                "{name}: {rows:?}"
            );
        }
    }
}
