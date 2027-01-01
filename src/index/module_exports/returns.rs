//! The return types that a Python file (0903) or a TypeScript file (0907)
//! writes for its functions and methods, for the `#ret:` rows of
//! [`super::rows`].
//!
//! A function outside functions, or a method of a class outside functions and
//! classes, has one when the file declares it once and its return type has a
//! form of 0847. A generator and a function that a decorator turns into
//! something else have none.

use super::{parts, text};
use crate::index::call_facts::{string_of, unwrapped};
use crate::index::call_graph::{python_type, script_type_of};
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

/// What the signatures of one name of a script say: the line of the row, or
/// `None` once one of them says nothing or another class.
type Signatures = BTreeMap<String, Option<String>>;

/// What a top level name of a script is as a type: `class\t<name>` for a class
/// or interface of the file, `from\tmodule\tmember` for an import. `None`
/// for any other declaration, such as a `type`, and for two of them.
pub(super) type Types<'c> = HashMap<&'c str, Option<String>>;

/// `(name, line)` of each row of a script (0907): of the functions and the
/// `const` arrows outside functions, and of the methods of the classes and
/// interfaces there. Each signature of a name has to say the same class, as
/// with overloads.
pub(super) fn script_returns(root: Node, content: &str) -> Vec<(String, String)> {
    if !content.contains(':') {
        return Vec::new();
    }
    let statements: Vec<Node> = parts(root)
        .into_iter()
        .filter_map(|statement| match statement.kind() {
            "export_statement" => statement.child_by_field_name("declaration"),
            _ => Some(statement),
        })
        // `declare function make(): Kit`
        .filter_map(|statement| match statement.kind() {
            "ambient_declaration" => parts(statement).first().copied(),
            _ => Some(statement),
        })
        .collect();
    let mut types = Types::new();
    for &statement in &statements {
        type_names(statement, content, &mut types);
    }
    let mut found = Signatures::new();
    for &statement in &statements {
        signatures(statement, content, &types, &mut found);
    }
    // `make = other` gives the name another value.
    if found.values().any(Option::is_some) {
        let mut nodes = vec![root];
        while let Some(node) = nodes.pop() {
            if node.kind() == "assignment_expression"
                && let Some(left) = node.child_by_field_name("left")
                && left.kind() == "identifier"
            {
                found.remove(text(left, content));
            }
            let mut cursor = node.walk();
            nodes.extend(node.named_children(&mut cursor));
        }
    }
    found
        .into_iter()
        .filter_map(|(name, line)| Some((name, line?)))
        .collect()
}

fn add_type<'c>(types: &mut Types<'c>, name: &'c str, line: Option<String>) {
    match types.get_mut(name) {
        Some(old) if *old != line => *old = None,
        Some(_) => {}
        None => {
            types.insert(name, line);
        }
    }
}

pub(super) fn type_names<'c>(statement: Node, content: &'c str, types: &mut Types<'c>) {
    let name = statement
        .child_by_field_name("name")
        .map(|name| text(name, content));
    match statement.kind() {
        "class_declaration" | "abstract_class_declaration" | "interface_declaration" => {
            if let Some(name) = name {
                add_type(types, name, Some(format!("class\t{name}")));
            }
        }
        "type_alias_declaration" | "enum_declaration" => {
            if let Some(name) = name {
                add_type(types, name, None);
            }
        }
        "import_statement" => {
            let source = statement
                .child_by_field_name("source")
                .and_then(|source| string_of(source, content));
            let Some(module) = source else {
                return;
            };
            let clauses = parts(statement).into_iter();
            for clause in clauses.filter(|clause| clause.kind() == "import_clause") {
                for part in parts(clause) {
                    if part.kind() == "identifier" {
                        let line = format!("from\t{module}\tdefault");
                        add_type(types, text(part, content), Some(line));
                    }
                    if part.kind() != "named_imports" {
                        continue;
                    }
                    for specifier in parts(part) {
                        if let Some(name) = specifier.child_by_field_name("name") {
                            let bound = specifier.child_by_field_name("alias").unwrap_or(name);
                            let line = format!("from\t{module}\t{}", text(name, content));
                            add_type(types, text(bound, content), Some(line));
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// Another signature of `name` says `line`.
fn add_signature(found: &mut Signatures, name: String, line: Option<String>) {
    match found.get_mut(&name) {
        Some(old) if *old != line => *old = None,
        Some(_) => {}
        None => {
            found.insert(name, line);
        }
    }
}

fn signatures(statement: Node, content: &str, types: &Types, found: &mut Signatures) {
    let name = statement.child_by_field_name("name");
    match statement.kind() {
        "function_declaration" | "function_signature" => {
            if let Some(name) = name {
                let line = script_returned(statement, content, types, None);
                add_signature(found, text(name, content).to_string(), line);
            }
        }
        "lexical_declaration" | "variable_declaration" => {
            for declarator in parts(statement) {
                let (Some(name), Some(value)) = (
                    declarator.child_by_field_name("name"),
                    declarator.child_by_field_name("value"),
                ) else {
                    continue;
                };
                if name.kind() != "identifier" {
                    continue;
                }
                let value = unwrapped(value);
                let line = matches!(value.kind(), "arrow_function" | "function_expression")
                    .then(|| script_returned(value, content, types, None))
                    .flatten();
                add_signature(found, text(name, content).to_string(), line);
            }
        }
        "class_declaration" | "abstract_class_declaration" | "interface_declaration" => {
            let (Some(name), Some(body)) = (name, statement.child_by_field_name("body")) else {
                return;
            };
            let owner = text(name, content);
            for member in parts(body) {
                let Some(name) = member.child_by_field_name("name") else {
                    continue;
                };
                let line = match member.kind() {
                    "method_definition" | "method_signature" | "abstract_method_signature" => {
                        // `a.size()` of a `get size()` calls what it returns.
                        let mut cursor = member.walk();
                        let accessor = member
                            .children(&mut cursor)
                            .any(|child| matches!(child.kind(), "get" | "set"));
                        (!accessor)
                            .then(|| script_returned(member, content, types, Some(statement)))
                            .flatten()
                    }
                    "public_field_definition" => {
                        let value = member.child_by_field_name("value").map(unwrapped);
                        let value = value.filter(|value| {
                            matches!(value.kind(), "arrow_function" | "function_expression")
                        });
                        // A field without a function is no signature.
                        let Some(value) = value else {
                            continue;
                        };
                        script_returned(value, content, types, Some(statement))
                    }
                    _ => continue,
                };
                let key = format!("{owner}.{}", text(name, content));
                add_signature(found, key, line);
            }
        }
        _ => {}
    }
}

/// The line of the row for the return type of the function `node`, of a method
/// of `class`. Nothing for a type parameter and for a form that names no one
/// class.
fn script_returned(
    node: Node,
    content: &str,
    types: &Types,
    class: Option<Node>,
) -> Option<String> {
    let annotation = node
        .child_by_field_name("return_type")
        .filter(|annotation| annotation.kind() == "type_annotation")?;
    let mut written = *parts(annotation).first()?;
    let mut awaited = "";
    // A `Promise` that the file declares or imports is a class as any other.
    if written.kind() == "generic_type"
        && !types.contains_key("Promise")
        && let Some(name) = written.child_by_field_name("name")
        && text(name, content) == "Promise"
    {
        let arguments = parts(written.child_by_field_name("type_arguments")?);
        let [argument] = arguments.as_slice() else {
            return None;
        };
        written = *argument;
        awaited = "await\t";
    }
    let mut named = text(written, content)
        .split('|')
        .map(str::trim)
        .filter(|part| !matches!(*part, "" | "null" | "undefined"));
    if (named.next(), named.next()) == (Some("this"), None) {
        return class.map(|_| format!("{awaited}this"));
    }
    let (name, _) = script_type_of(written, content)?;
    // A type parameter says nothing, also when a class has its name.
    let hidden = [Some(node), class].into_iter().flatten().any(|of| {
        of.child_by_field_name("type_parameters")
            .into_iter()
            .flat_map(parts)
            .filter_map(|parameter| parameter.child_by_field_name("name"))
            .any(|parameter| text(parameter, content) == name)
    });
    if hidden {
        return None;
    }
    let line = types.get(name)?.as_deref()?;
    Some(format!("{awaited}{line}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows of the TypeScript `content`, as `name=line`.
    fn script_rows(content: &str) -> Vec<String> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            .expect("the grammar");
        let tree = crate::index::syntax_tree::parse(&mut parser, content).expect("a tree");
        script_returns(tree.root_node(), content)
            .into_iter()
            .map(|(name, line)| format!("{name}={}", line.replace('\t', " ")))
            .collect()
    }

    #[test]
    fn a_function_and_a_method_of_a_script_give_the_class_of_their_return_type() {
        let content = "\
import type { Kit } from './kit';
import Other, { Third as Last } from './other';
class Local {}
export function make(): Kit { return x; }
export const arrow = (a: string): Local | null => x;
const late = async (): Promise<Other<string> | undefined> => x;
export declare function ambient(): Last;
export function over(a: string): Kit;
export function over(a: number): Kit;
export function over(a: any): Kit { return x; }
export class Box {
    open(): this { return this; }
    load = (): Kit => x;
    static create(): Box { return x; }
    later(): Promise<this> { return x; }
}
export interface Api {
    call(): Local;
}
";
        assert_eq!(
            script_rows(content),
            [
                "Api.call=class Local",
                "Box.create=class Box",
                "Box.later=await this",
                "Box.load=from ./kit Kit",
                "Box.open=this",
                "ambient=from ./other Third",
                "arrow=class Local",
                "late=await from ./other default",
                "make=from ./kit Kit",
                "over=from ./kit Kit",
            ]
        );
    }

    #[test]
    fn a_return_type_of_a_script_that_is_not_sure_gives_no_row() {
        for content in [
            "function f() {}",
            "function f(): void {}",
            "function f(): this {}",
            "function f(): Unknown {}",
            "class A {} class B {} function f(): A | B {}",
            "import * as ns from './a'; function f(): ns.Kit {}",
            "type Kit = Other; function f(): Kit {}",
            "class T {} function f<T>(): T {}",
            "class T {} class A<T> { f(): T {} }",
            "class T {} const f = <T,>(): T => x;",
            "class A {} class B {} function f(a: A): A; function f(a: B): B; function f(a: any): any {}",
            "class A {} function f(a: A): A; function f(a: any) {}",
            "class A {} function f(): A {} f = other;",
            "class A {} class K { get f(): A { return x; } }",
            "class A {} function g() { function f(): A {} }",
            "class A {} function f(): Promise<Promise<A>> {}",
            "class A {} function f(): A[] {}",
            "class A {} function f(x: unknown): x is A {}",
        ] {
            assert!(script_rows(content).is_empty(), "{content}");
        }
    }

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
