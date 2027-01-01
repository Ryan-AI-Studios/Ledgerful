//! The return types that a Python file writes for its functions and methods
//! (0903), for the `#ret:` rows of [`super::rows`].
//!
//! A function outside functions, or a method of a class outside functions and
//! classes, has one when the file declares it once and its return type has a
//! form of 0847. A generator and a function that a decorator turns into
//! something else have none.

use super::{parts, text};
use crate::index::call_graph::python_type;
use std::collections::{BTreeMap, HashMap, HashSet};
use tree_sitter::Node;

/// With these in front, a call of the function does not give what is written.
const OTHER_VALUE: [&str; 4] = [
    "property",
    "cached_property",
    "contextmanager",
    "asynccontextmanager",
];

#[derive(Clone, Copy)]
enum Place {
    Module,
    /// The body of the class of this number.
    Class(usize),
    /// Inside a function or a nested class.
    Inside,
}

struct Class<'c> {
    name: &'c str,
    /// Its type parameters and what its body declares: no such name is the
    /// class of the module in a return type of a method.
    hidden: HashSet<&'c str>,
}

struct Found<'c> {
    key: String,
    class: &'c str,
    awaited: bool,
    generator: bool,
}

/// `(name, line)` of each row.
pub(super) fn python_returns(root: Node, content: &str) -> Vec<(String, String)> {
    if !content.contains("->") {
        return Vec::new();
    }
    let mut classes: Vec<Class> = Vec::new();
    let mut found: Vec<Found> = Vec::new();
    let mut declared: HashMap<String, usize> = HashMap::new();
    let mut variables: HashSet<&str> = HashSet::new();
    // With each node, where it stands, and the function of `found` whose own
    // body it is in.
    let mut nodes: Vec<(Node, Place, Option<usize>)> = vec![(root, Place::Module, None)];
    while let Some((node, place, function)) = nodes.pop() {
        let mut inside = (place, function);
        match node.kind() {
            "function_definition" => {
                inside = (Place::Inside, None);
                if let Some(name) = node.child_by_field_name("name") {
                    let name = text(name, content);
                    let class = match place {
                        Place::Class(class) => classes.get(class),
                        _ => None,
                    };
                    if let Some(key) = key_of(place, class, name) {
                        *declared.entry(key.clone()).or_default() += 1;
                        if let Some(one) = returned(node, content, class, key) {
                            inside.1 = Some(found.len());
                            found.push(one);
                        }
                    }
                }
            }
            "class_definition" => {
                inside = (Place::Inside, None);
                if matches!(place, Place::Module)
                    && let Some(name) = node.child_by_field_name("name")
                {
                    let mut hidden = type_parameters(node, content);
                    hidden.extend(body_names(node, content));
                    inside.0 = Place::Class(classes.len());
                    classes.push(Class {
                        name: text(name, content),
                        hidden,
                    });
                }
            }
            "lambda" => inside.1 = None,
            "yield" => {
                if let Some(function) = function
                    && let Some(one) = found.get_mut(function)
                {
                    one.generator = true;
                }
            }
            "assignment" => {
                variables.extend(type_variable(node, content));
                // `make = wrap(make)` gives the name another value.
                if let Some(left) = node.child_by_field_name("left")
                    && left.kind() == "identifier"
                    && node.child_by_field_name("right").is_some()
                {
                    let class = match place {
                        Place::Class(class) => classes.get(class),
                        _ => None,
                    };
                    if let Some(key) = key_of(place, class, text(left, content)) {
                        *declared.entry(key).or_default() += 1;
                    }
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        nodes.extend(
            node.named_children(&mut cursor)
                .map(|child| (child, inside.0, inside.1)),
        );
    }
    let mut rows = BTreeMap::new();
    for one in found {
        if one.generator
            || declared.get(&one.key) != Some(&1)
            || variables.contains(root_of(one.class))
        {
            continue;
        }
        let line = if one.awaited {
            format!("await\t{}", one.class)
        } else {
            one.class.to_string()
        };
        rows.insert(one.key, line);
    }
    rows.into_iter().collect()
}

/// `models` of `models.Kit`.
fn root_of(named: &str) -> &str {
    named.split('.').next().unwrap_or(named)
}

/// `make` or `Kit.create`, for what a call from elsewhere can name.
fn key_of(place: Place, class: Option<&Class>, name: &str) -> Option<String> {
    match (place, class) {
        (Place::Module, _) => Some(name.to_string()),
        (_, Some(class)) => Some(format!("{}.{name}", class.name)),
        _ => None,
    }
}

/// What the return type of the `def` `node` says, if it says a class.
fn returned<'c>(
    node: Node,
    content: &'c str,
    class: Option<&Class<'c>>,
    key: String,
) -> Option<Found<'c>> {
    let written = text(node.child_by_field_name("return_type")?, content);
    // `typing.Self` has a dot, which no form of a written type has.
    let own = ["Self", "typing.Self", "typing_extensions.Self"]
        .into_iter()
        .any(|own| {
            let bare = written.trim_matches(['"', '\'']);
            bare == own
                || bare == format!("Optional[{own}]")
                || bare == format!("{own} | None")
                || bare == format!("None | {own}")
        });
    let named = if own {
        class?;
        "Self"
    } else {
        let named = python_type(written)?;
        // Of `models.Kit` (0904), `models` can be hidden.
        let root = root_of(named);
        let hidden = type_parameters(node, content).contains(root)
            || class.is_some_and(|class| class.hidden.contains(root));
        if hidden || named.rsplit('.').next() == Some("Self") {
            return None;
        }
        named
    };
    if other_value(node, content) {
        return None;
    }
    Some(Found {
        key,
        class: named,
        awaited: node.child(0).is_some_and(|first| first.kind() == "async"),
        generator: false,
    })
}

fn other_value(node: Node, content: &str) -> bool {
    let decorated = node
        .parent()
        .filter(|parent| parent.kind() == "decorated_definition");
    decorated.is_some_and(|decorated| {
        parts(decorated)
            .into_iter()
            .filter(|part| part.kind() == "decorator")
            .any(|decorator| {
                let used = text(decorator, content).trim_start_matches('@');
                let used = used.split('(').next().unwrap_or_default().trim();
                let used = used.rsplit('.').next().unwrap_or_default();
                OTHER_VALUE.contains(&used)
            })
    })
}

/// The names of `[T, *Ts]` of a `def` or `class`.
fn type_parameters<'c>(node: Node, content: &'c str) -> HashSet<&'c str> {
    let Some(list) = node.child_by_field_name("type_parameters") else {
        return HashSet::new();
    };
    parts(list)
        .into_iter()
        .filter_map(|parameter| {
            // The name comes first, a bound or a default after it.
            let mut name = Some(parameter);
            while let Some(part) = name.filter(|part| part.kind() != "identifier") {
                name = parts(part).first().copied();
            }
            name.map(|name| text(name, content))
        })
        .collect()
}

/// What the statements of the class body itself declare.
fn body_names<'c>(class: Node, content: &'c str) -> Vec<&'c str> {
    let Some(body) = class.child_by_field_name("body") else {
        return Vec::new();
    };
    parts(body)
        .into_iter()
        .filter_map(|statement| {
            let statement = match statement.kind() {
                "decorated_definition" => statement.child_by_field_name("definition")?,
                "expression_statement" => parts(statement).first().copied()?,
                _ => statement,
            };
            let name = match statement.kind() {
                "class_definition" => statement.child_by_field_name("name")?,
                // `name: T` alone binds nothing.
                "assignment" if statement.child_by_field_name("right").is_some() => {
                    statement.child_by_field_name("left")?
                }
                _ => return None,
            };
            (name.kind() == "identifier").then(|| text(name, content))
        })
        .collect()
}

/// `T` of `T = TypeVar("T")`: it is no class.
fn type_variable<'c>(node: Node, content: &'c str) -> Option<&'c str> {
    let left = node.child_by_field_name("left")?;
    let value = node.child_by_field_name("right")?;
    let function = value.child_by_field_name("function")?;
    let called = text(function, content).rsplit('.').next()?;
    (left.kind() == "identifier" && called == "TypeVar").then(|| text(left, content))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows of `content`, as `name=type`.
    fn rows(content: &str) -> Vec<String> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_python::LANGUAGE.into())
            .expect("the grammar");
        let tree = crate::index::syntax_tree::parse(&mut parser, content).expect("a tree");
        python_returns(tree.root_node(), content)
            .into_iter()
            .map(|(name, line)| format!("{name}={}", line.replace('\t', " ")))
            .collect()
    }

    #[test]
    fn a_function_and_a_method_give_the_class_of_their_return_type() {
        let content = "\
def make() -> Kit:
    def inner() -> Other:
        yield 1
    return Kit()
async def later() -> \"Kit | None\":
    pass
if X:
    def maybe() -> Optional[Repo[User]]:
        pass
class Kit:
    def load(cls) -> Self:
        pass
    async def open(self) -> typing.Self:
        pass
    @classmethod
    def new(cls) -> \"Self\":
        pass
    @abc.abstractmethod
    def box(self) -> Box:
        pass
";
        assert_eq!(
            rows(content),
            [
                "Kit.box=Box",
                "Kit.load=Self",
                "Kit.new=Self",
                "Kit.open=await Self",
                "later=await Kit",
                "make=Kit",
                "maybe=Repo",
            ]
        );
    }

    #[test]
    fn a_class_behind_a_module_keeps_the_module() {
        let content = "\
def make() -> models.Kit:
    pass
async def later() -> \"Optional[a.b.Kit[T]]\":
    pass
";
        assert_eq!(rows(content), ["later=await a.b.Kit", "make=models.Kit"]);
    }

    #[test]
    fn a_return_type_that_is_not_sure_gives_no_row() {
        for content in [
            "def f():\n    pass\n",
            "def f() -> None:\n    pass\n",
            "def f() -> Self:\n    pass\n",
            "def f() -> typing_alias.Self:\n    pass\n",
            "def f[models]() -> models.Kit:\n    pass\n",
            "class A:\n    models = 1\n    def f(self) -> models.Kit:\n        pass\n",
            "models = TypeVar(\"models\")\ndef f() -> models.Kit:\n    pass\n",
            "def f() -> Kit | Other:\n    pass\n",
            "def f() -> Kit:\n    yield 1\n",
            "def f() -> Kit:\n    x = yield\n",
            "def f() -> Kit:\n    pass\ndef f() -> Kit:\n    pass\n",
            "@overload\ndef f() -> Kit:\n    pass\ndef f(a):\n    pass\n",
            "def f() -> Kit:\n    pass\nf = wrap(f)\n",
            "class A:\n    def f(self) -> Kit:\n        pass\n    f = wrap(f)\n",
            "@property\ndef f() -> Kit:\n    pass\n",
            "@functools.cached_property\ndef f() -> Kit:\n    pass\n",
            "@contextmanager\ndef f() -> Kit:\n    pass\n",
            "@contextlib.asynccontextmanager\nasync def f() -> Kit:\n    pass\n",
            "def f[T]() -> T:\n    pass\n",
            "class A[T]:\n    def f(self) -> T:\n        pass\n",
            "T = TypeVar(\"T\")\ndef f() -> T:\n    pass\n",
            "def f() -> T:\n    pass\nT = typing.TypeVar(\"T\", bound=Kit)\n",
            "class A:\n    class Kit:\n        pass\n    def f(self) -> Kit:\n        pass\n",
            "class A:\n    class B:\n        def f(self) -> Kit:\n            pass\n",
            "def g():\n    def f() -> Kit:\n        pass\n",
        ] {
            assert!(rows(content).is_empty(), "{content}");
        }
    }
}
