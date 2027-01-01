//! Whether a decorator is given a function and can call or keep it (0909).
//!
//! A few decorators of Python only change how a function is called or say
//! something of it. One of them counts only when its name is that of the
//! standard library or `typing_extensions`, or the builtin: a package can give
//! the same name to something that keeps the function.

use std::collections::HashMap;
use tree_sitter::Node;

/// The metadata key of a function with a decorator that is not one of those.
pub(crate) const KEPT_BY_DECORATOR: &str = "kept_by_decorator";

/// What gives a name of the file.
enum Source<'c> {
    /// `import m` or `import a.b as m`, by the module.
    Module(&'c str),
    /// `from module import member`.
    Member(&'c str, &'c str),
    /// A `def`, a `class` or an assignment outside functions.
    Own,
}

/// The names of a file with what gives them.
#[derive(Default)]
pub(super) struct Names<'c> {
    content: &'c str,
    bound: HashMap<&'c str, Vec<Source<'c>>>,
}

impl<'c> Names<'c> {
    pub(super) fn read(root: Node, content: &'c str) -> Self {
        let mut names = Self {
            content,
            bound: HashMap::new(),
        };
        // Without `@` there is no decorator to judge.
        if !content.contains('@') {
            return names;
        }
        // Without recursion: a generated file can nest deeper than the stack.
        let mut cursor = root.walk();
        let mut nodes = vec![(root, false)];
        while let Some((node, inside)) = nodes.pop() {
            match node.kind() {
                "import_statement" => names.import(node, None),
                "import_from_statement" => {
                    if let Some(module) = node.child_by_field_name("module_name") {
                        names.import(node, Some(names.text(module)));
                    }
                }
                "function_definition" | "class_definition" if !inside => {
                    if let Some(name) = node.child_by_field_name("name") {
                        names.bind(names.text(name), Source::Own);
                    }
                }
                "assignment" if !inside => {
                    if let Some(left) = node.child_by_field_name("left")
                        && left.kind() == "identifier"
                    {
                        names.bind(names.text(left), Source::Own);
                    }
                }
                _ => {}
            }
            let inside = inside || node.kind() == "function_definition";
            nodes.extend(
                node.named_children(&mut cursor)
                    .map(|child| (child, inside)),
            );
        }
        names
    }

    fn text(&self, node: Node) -> &'c str {
        node.utf8_text(self.content.as_bytes()).unwrap_or_default()
    }

    fn bind(&mut self, name: &'c str, source: Source<'c>) {
        self.bound.entry(name).or_default().push(source);
    }

    /// The names of an import; `from` is the module of `from .. import`.
    fn import(&mut self, statement: Node, from: Option<&'c str>) {
        let mut cursor = statement.walk();
        for name in statement.children_by_field_name("name", &mut cursor) {
            let (written, alias) = match name.child_by_field_name("name") {
                Some(written) => (self.text(written), name.child_by_field_name("alias")),
                None => (self.text(name), None),
            };
            let alias = alias.map(|alias| self.text(alias));
            match from {
                Some(module) => {
                    let source = Source::Member(module, written);
                    self.bind(alias.unwrap_or(written), source);
                }
                // `import a.b` binds `a`.
                None => {
                    let first = written.split('.').next().unwrap_or(written);
                    match alias {
                        Some(alias) => self.bind(alias, Source::Module(written)),
                        None => self.bind(first, Source::Module(first)),
                    }
                }
            }
        }
    }

    /// Whether some decorator of `decorated`, a `decorated_definition`, can
    /// call or keep the function.
    pub(super) fn keeps(&self, decorated: Node) -> bool {
        let mut cursor = decorated.walk();
        decorated
            .named_children(&mut cursor)
            .filter(|child| child.kind() == "decorator")
            .any(|decorator| {
                let mut cursor = decorator.walk();
                let expression = decorator
                    .named_children(&mut cursor)
                    .find(|part| !part.is_extra());
                !expression.is_some_and(|expression| self.harmless(expression))
            })
    }

    fn harmless(&self, expression: Node) -> bool {
        let (target, called) = match expression.child_by_field_name("function") {
            Some(function) if expression.kind() == "call" => (function, true),
            _ => (expression, false),
        };
        match target.kind() {
            "identifier" => {
                let name = self.text(target);
                match self.bound.get(name) {
                    None => only_says("builtins", name, called),
                    Some(sources) => sources.iter().all(|source| {
                        matches!(source, Source::Member(module, member)
                            if only_says(module, member, called))
                    }),
                }
            }
            "attribute" => {
                let (Some(object), Some(name)) = (
                    target.child_by_field_name("object"),
                    target.child_by_field_name("attribute"),
                ) else {
                    return false;
                };
                let name = self.text(name);
                self.bound.get(self.text(object)).is_some_and(|sources| {
                    sources.iter().all(|source| {
                        matches!(source, Source::Module(module)
                            if only_says(module, name, called))
                    })
                })
            }
            _ => false,
        }
    }
}

/// Whether `name` of `module`, used as a decorator and `called` with arguments
/// or not, only changes how the function is called or says something of it.
fn only_says(module: &str, name: &str, called: bool) -> bool {
    match (module, name) {
        ("builtins", "staticmethod" | "classmethod")
        | ("abc", "abstractmethod")
        | ("typing" | "typing_extensions", "override" | "overload" | "final" | "no_type_check")
        | ("functools", "cache") => !called,
        ("warnings" | "typing_extensions", "deprecated") | ("functools", "wraps") => called,
        ("functools", "lru_cache") => true,
        _ => false,
    }
}
