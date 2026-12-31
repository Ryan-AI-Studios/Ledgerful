//! Express and Fastify routes, read from the syntax tree (0884). A row can be
//! missing for a form that `docs/Features.md` does not list, but it is never
//! wrong, so whatever cannot be told gives no row or no prefix.

use crate::index::call_facts::{pattern_names, unwrapped};
use crate::index::routes::{ExtractedRoute, FileRoutes, LinkedMount};
use crate::index::symbols::Symbol;
use miette::{IntoDiagnostic, Result};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tree_sitter::{Node, Parser};

use super::common::{function_value, is_function};

const METHODS: &[&str] = &[
    "get", "post", "put", "delete", "patch", "head", "options", "all",
];
/// A longer chain of routers, calls or members is not followed.
const MAX_CHAIN: usize = 32;
const ANONYMOUS: &str = "anonymous";
/// Objects of these names are the app when the file does not say what they are.
const APP_NAMES: &[&str] = &["app", "server", "fastify"];

pub fn extract_routes(
    path: &Path,
    content: &str,
    symbols: &[Symbol],
) -> Result<Vec<ExtractedRoute>> {
    Ok(extract_file_routes(path, content, symbols)?.routes)
}

/// The routes of a file and what it mounts from other files.
pub fn extract_file_routes(path: &Path, content: &str, _symbols: &[Symbol]) -> Result<FileRoutes> {
    let mut parser = Parser::new();
    let language = super::select_ts_language(Some(path));
    parser.set_language(&language).into_diagnostic()?;

    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;

    // What an object is and where it is mounted can be said below its routes,
    // so the whole file is read before the first row.
    let mut reader = Reader::new(content);
    reader.walk(tree.root_node());
    Ok(reader.read())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framework {
    Express,
    Fastify,
}

/// What a name or an expression is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Value {
    /// An object that routes can be registered on.
    Object(usize),
    /// The package `express`, its `Router`, and its types of an app.
    Express,
    ExpressRouter,
    ExpressType,
    /// The function of `fastify`, and its types of an instance and a plugin.
    Fastify,
    FastifyInstance,
    FastifyPlugin,
    /// From another package.
    Package,
    /// The file does not say: the name decides.
    Unexplained,
    /// The id of the node of a function of this file.
    Function(usize),
    /// An object or array written out.
    Data,
    /// Surely no app or router.
    Other,
    /// From a file of the project, an entry of `Reader::imports`. In every
    /// other way it is `Unexplained`.
    Imported(usize),
}

/// What is imported from a file of the project.
#[derive(Debug, Clone, Copy)]
struct Import<'c> {
    module: &'c str,
    /// `None` for the module as a whole.
    name: Option<&'c str>,
}

/// A `use` or `register` of something imported.
struct Link {
    parent: Parent,
    register: bool,
    import: usize,
    /// `None` when it cannot be told.
    prefix: Option<String>,
}

/// The outermost router above an object, when another file can import it, and
/// the prefix from there down. `None`: cannot be told.
type Top<'c> = Option<(Option<&'c str>, String)>;

/// What a written type says.
#[derive(Debug, Clone, Copy)]
enum Typed {
    Object(Framework),
    Plugin,
    Other,
    Unknown,
}

#[derive(Debug, Clone, Copy)]
enum Parent {
    Object(usize),
    /// Not a plain name, such as `this.app`.
    Nameless,
    Unknown,
}

/// A `use` or `register` of an object.
struct Mount {
    parent: Parent,
    register: bool,
    /// `None` when it cannot be told.
    prefix: Option<String>,
}

struct Object<'c> {
    name: &'c str,
    /// Set when the file says what made it, or its type.
    made: Option<Framework>,
    mounts: Vec<Mount>,
    /// Made by `Router`.
    router: bool,
    parameter: bool,
    /// Only its written type says what it is.
    only_typed: bool,
}

/// The handler of a route: its name, and its text for the evidence.
#[derive(Debug, Clone)]
struct Handler<'c> {
    name: &'c str,
    text: String,
}

/// A registration whose framework and prefix are known only after the walk.
struct Pending<'c> {
    object: usize,
    variable: &'c str,
    /// The form is one of this framework only.
    only: Option<Framework>,
    methods: Vec<String>,
    paths: Vec<&'c str>,
    handler: Handler<'c>,
    /// The last argument is an object written out, which for Fastify holds the
    /// handler. `Some(None)`: it holds none.
    options: Option<Option<Handler<'c>>>,
    arguments: Vec<String>,
    at: usize,
}

enum Step<'t> {
    Enter(Node<'t>),
    /// Forgets the names declared since this many.
    Leave(usize),
}

/// The named children of `node` without comments.
fn parts(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| child.kind() != "comment")
        .collect()
}

fn call_arguments(call: Node<'_>) -> Vec<Node<'_>> {
    call.child_by_field_name("arguments")
        .filter(|list| list.kind() == "arguments")
        .map(parts)
        .unwrap_or_default()
}

/// The object and the property of the member that `call` calls.
fn member_call(call: Node<'_>) -> Option<(Node<'_>, Node<'_>)> {
    if call.kind() != "call_expression" {
        return None;
    }
    let function = call
        .child_by_field_name("function")
        .filter(|function| function.kind() == "member_expression")?;
    Some((
        function.child_by_field_name("object")?,
        function.child_by_field_name("property")?,
    ))
}

/// `node` without the parentheses and type casts around it. Not without
/// `await`, which gives another value than a name has.
fn uncast(mut node: Node<'_>) -> Node<'_> {
    while matches!(
        node.kind(),
        "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression"
    ) {
        let Some(inner) = parts(node).first().copied() else {
            break;
        };
        node = inner;
    }
    node
}

/// Whether the module is a file of the project.
fn is_local(module: &str) -> bool {
    ["./", "../", "/", "@/", "~/", "#"]
        .iter()
        .any(|start| module.starts_with(start))
        || matches!(module, "." | "..")
}

/// What a value of the name `property` of `holder` is.
fn member(holder: Value, property: &str) -> Value {
    match holder {
        Value::Express => match property {
            "Router" => Value::ExpressRouter,
            "Application" | "Express" | "IRouter" => Value::ExpressType,
            _ => Value::Package,
        },
        Value::Fastify => match property {
            "fastify" | "default" => Value::Fastify,
            "FastifyInstance" => Value::FastifyInstance,
            name if name.starts_with("FastifyPlugin") => Value::FastifyPlugin,
            _ => Value::Package,
        },
        Value::Package => Value::Package,
        _ => Value::Unexplained,
    }
}

/// `front` and the prefix of one mount.
pub(crate) fn join_prefix(front: &str, prefix: &str) -> String {
    let prefix = prefix.trim_end_matches('/');
    if prefix.is_empty() || prefix.starts_with('/') {
        format!("{front}{prefix}")
    } else {
        format!("{front}/{prefix}")
    }
}

struct Reader<'t, 'c> {
    content: &'c str,
    objects: Vec<Object<'c>>,
    /// What each name is, the innermost scope last.
    names: HashMap<&'c str, Vec<Value>>,
    /// The names of the open scopes, in the order they were declared.
    declared: Vec<&'c str>,
    /// The object of each node that makes one.
    made: HashMap<usize, usize>,
    /// The object of each name that the file does not explain.
    free: HashMap<&'c str, usize>,
    /// The object of the first parameter of each function.
    first_parameters: HashMap<usize, usize>,
    functions: HashMap<usize, Node<'t>>,
    /// Functions with the type of a Fastify plugin.
    plugins: HashSet<usize>,
    imports_express: bool,
    imports_fastify: bool,
    pending: Vec<Pending<'c>>,
    imports: Vec<Import<'c>>,
    links: Vec<Link>,
    /// Each export of the file: the name and what leaves under it.
    exports: Vec<(&'c str, Value)>,
}

impl<'t, 'c> Reader<'t, 'c> {
    fn new(content: &'c str) -> Self {
        Self {
            content,
            objects: Vec::new(),
            names: HashMap::new(),
            declared: Vec::new(),
            made: HashMap::new(),
            free: HashMap::new(),
            first_parameters: HashMap::new(),
            functions: HashMap::new(),
            plugins: HashSet::new(),
            imports_express: false,
            imports_fastify: false,
            pending: Vec::new(),
            imports: Vec::new(),
            links: Vec::new(),
            exports: Vec::new(),
        }
    }

    fn text(&self, node: Node<'_>) -> &'c str {
        self.content.get(node.byte_range()).unwrap_or("")
    }

    /// The value of a string that can be read as written.
    fn literal(&self, node: Node<'_>) -> Option<&'c str> {
        if node.has_error() || !matches!(node.kind(), "string" | "template_string") {
            return None;
        }
        if parts(node)
            .iter()
            .any(|part| part.kind() == "template_substitution")
        {
            return None;
        }
        let written = self.text(node);
        let value = written.get(1..written.len().checked_sub(1)?)?;
        (!value.contains('\\')).then_some(value)
    }

    // Names.

    fn declare(&mut self, name: &'c str, value: Value) {
        self.names.entry(name).or_default().push(value);
        self.declared.push(name);
    }

    /// Gives the innermost `name` a new value.
    fn assign(&mut self, name: &'c str, value: Value) {
        let values = self.names.entry(name).or_default();
        match values.last_mut() {
            Some(last) => *last = value,
            None => values.push(value),
        }
    }

    fn lookup(&self, name: &str) -> Option<Value> {
        self.names
            .get(name)
            .and_then(|values| values.last().copied())
    }

    fn new_object(&mut self, name: &'c str, made: Option<Framework>) -> usize {
        self.objects.push(Object {
            name,
            made,
            mounts: Vec::new(),
            router: false,
            parameter: false,
            only_typed: false,
        });
        self.objects.len() - 1
    }

    fn object_of(&mut self, node: Node<'_>, name: &'c str, made: Option<Framework>) -> usize {
        if let Some(&object) = self.made.get(&node.id()) {
            return object;
        }
        let object = self.new_object(name, made);
        self.made.insert(node.id(), object);
        object
    }

    fn router_of(&mut self, node: Node<'_>) -> usize {
        let object = self.object_of(node, "", Some(Framework::Express));
        self.objects[object].router = true;
        object
    }

    fn free_object(&mut self, name: &'c str) -> usize {
        if let Some(&object) = self.free.get(name) {
            return object;
        }
        let object = self.new_object(name, None);
        self.free.insert(name, object);
        object
    }

    // Values.

    fn imported(&mut self, module: &'c str, name: Option<&'c str>) -> Value {
        self.imports.push(Import { module, name });
        Value::Imported(self.imports.len() - 1)
    }

    /// [`member`], also of what is imported.
    fn member_of(&mut self, holder: Value, property: &'c str) -> Value {
        let Value::Imported(import) = holder else {
            return member(holder, property);
        };
        match self.imports[import] {
            Import { module, name: None } => self.imported(module, Some(property)),
            _ => Value::Unexplained,
        }
    }

    fn module(&mut self, module: &'c str) -> Value {
        match module {
            "express" => {
                self.imports_express = true;
                Value::Express
            }
            "fastify" => {
                self.imports_fastify = true;
                Value::Fastify
            }
            _ if is_local(module) => self.imported(module, None),
            _ => Value::Package,
        }
    }

    fn function(&mut self, node: Node<'t>) -> Value {
        self.functions.insert(node.id(), node);
        Value::Function(node.id())
    }

    fn eval(&mut self, node: Node<'t>, depth: usize) -> Value {
        if depth > MAX_CHAIN {
            return Value::Unexplained;
        }
        let node = unwrapped(node);
        match node.kind() {
            "identifier" => self.lookup(self.text(node)).unwrap_or(Value::Unexplained),
            "member_expression" => {
                let (Some(object), Some(property)) = (
                    node.child_by_field_name("object"),
                    node.child_by_field_name("property"),
                ) else {
                    return Value::Unexplained;
                };
                let holder = self.eval(object, depth + 1);
                self.member_of(holder, self.text(property))
            }
            "call_expression" => self.call_value(node, depth),
            "new_expression" => {
                let Some(constructor) = node.child_by_field_name("constructor") else {
                    return Value::Unexplained;
                };
                // `new Map()` is a global.
                let global = constructor.kind() == "identifier"
                    && self.lookup(self.text(constructor)).is_none();
                match self.eval(constructor, depth + 1) {
                    Value::ExpressRouter => Value::Object(self.router_of(node)),
                    Value::Package => Value::Other,
                    _ if global => Value::Other,
                    _ => Value::Unexplained,
                }
            }
            "object" | "array" => Value::Data,
            "string" | "template_string" | "number" | "regex" | "class" | "true" | "false" => {
                Value::Other
            }
            _ => match function_value(node) {
                Some(function) => self.function(function),
                None => Value::Unexplained,
            },
        }
    }

    fn call_value(&mut self, call: Node<'t>, depth: usize) -> Value {
        let Some(function) = call.child_by_field_name("function") else {
            return Value::Unexplained;
        };
        if function.kind() == "identifier" && self.text(function) == "require" {
            let arguments = call_arguments(call);
            return match arguments.first().and_then(|a| self.literal(*a)) {
                Some(module) => self.module(module),
                None => Value::Unexplained,
            };
        }
        if let Some((object, property)) = member_call(call)
            && self.text(property) == "withTypeProvider"
        {
            return self.eval(object, depth + 1);
        }
        match self.eval(function, depth + 1) {
            Value::Express => Value::Object(self.object_of(call, "", Some(Framework::Express))),
            Value::ExpressRouter => Value::Object(self.router_of(call)),
            Value::Fastify => Value::Object(self.object_of(call, "", Some(Framework::Fastify))),
            Value::Package => Value::Other,
            _ => Value::Unexplained,
        }
    }

    fn typed(&mut self, annotation: Node<'t>) -> Typed {
        let Some(mut written) = parts(annotation).first().copied() else {
            return Typed::Unknown;
        };
        if written.kind() == "generic_type"
            && let Some(name) = written.child_by_field_name("name")
        {
            written = name;
        }
        let value = match written.kind() {
            "type_identifier" => {
                let name = self.text(written);
                match self.lookup(name) {
                    None if name == "FastifyInstance" => Value::FastifyInstance,
                    None => return Typed::Unknown,
                    Some(value) => value,
                }
            }
            "nested_type_identifier" => {
                let (Some(module), Some(name)) = (
                    written.child_by_field_name("module"),
                    written.child_by_field_name("name"),
                ) else {
                    return Typed::Unknown;
                };
                let holder = self.eval(module, 0);
                member(holder, self.text(name))
            }
            _ => return Typed::Unknown,
        };
        match value {
            Value::ExpressRouter | Value::ExpressType => Typed::Object(Framework::Express),
            Value::FastifyInstance => Typed::Object(Framework::Fastify),
            Value::FastifyPlugin => Typed::Plugin,
            Value::Package => Typed::Other,
            _ => Typed::Unknown,
        }
    }

    // Declarations.

    fn import(&mut self, statement: Node<'t>) {
        let source = statement
            .child_by_field_name("source")
            .and_then(|source| self.literal(source));
        for clause in parts(statement) {
            if clause.kind() == "import_require_clause" {
                let module = clause
                    .child_by_field_name("source")
                    .and_then(|source| self.literal(source));
                if let Some(module) = module
                    && let Some(name) = parts(clause).first().copied()
                    && name.kind() == "identifier"
                {
                    let value = self.module(module);
                    self.declare(self.text(name), value);
                }
            }
            let Some(module) = source.filter(|_| clause.kind() == "import_clause") else {
                continue;
            };
            let value = self.module(module);
            let provider = module.starts_with("@fastify/type-provider")
                || module.starts_with("fastify-type-provider");
            let default = match value {
                Value::Imported(_) => self.imported(module, Some("default")),
                _ => value,
            };
            for imported in parts(clause) {
                match imported.kind() {
                    "identifier" => self.declare(self.text(imported), default),
                    "namespace_import" => {
                        if let Some(name) = parts(imported).first().copied() {
                            self.declare(self.text(name), value);
                        }
                    }
                    "named_imports" => {
                        for specifier in parts(imported) {
                            let Some(name) = specifier.child_by_field_name("name") else {
                                continue;
                            };
                            let local = specifier.child_by_field_name("alias").unwrap_or(name);
                            let name = self.text(name);
                            let value = match name {
                                "default" => default,
                                _ if provider && name.starts_with("FastifyPlugin") => {
                                    Value::FastifyPlugin
                                }
                                _ => self.member_of(value, name),
                            };
                            self.declare(self.text(local), value);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// The names of one declarator, each with its value.
    fn declarator(&mut self, declarator: Node<'t>) -> Vec<(&'c str, Value)> {
        let Some(name) = declarator.child_by_field_name("name") else {
            return Vec::new();
        };
        let value = declarator.child_by_field_name("value");
        match name.kind() {
            "identifier" => {
                let typed = match declarator.child_by_field_name("type") {
                    Some(annotation) => self.typed(annotation),
                    None => Typed::Unknown,
                };
                let found = value.map_or(Value::Unexplained, |value| self.eval(value, 0));
                let name = self.text(name);
                let found = match (typed, found) {
                    (_, Value::Object(object)) => Value::Object(object),
                    (Typed::Object(framework), _) => {
                        let object = self.object_of(declarator, name, Some(framework));
                        self.objects[object].only_typed = true;
                        Value::Object(object)
                    }
                    (Typed::Other, _) => Value::Other,
                    (Typed::Plugin, Value::Function(function)) => {
                        self.plugins.insert(function);
                        found
                    }
                    _ => found,
                };
                vec![(name, found)]
            }
            "object_pattern" => {
                let module = value.map_or(Value::Unexplained, |value| self.eval(value, 0));
                let mut bound = Vec::new();
                for part in parts(name) {
                    match part.kind() {
                        "shorthand_property_identifier_pattern" => {
                            let name = self.text(part);
                            bound.push((name, self.member_of(module, name)));
                        }
                        "pair_pattern" => {
                            let key = part.child_by_field_name("key");
                            let target = part.child_by_field_name("value");
                            if let (Some(key), Some(target)) = (key, target)
                                && target.kind() == "identifier"
                            {
                                let value = self.member_of(module, self.text(key));
                                bound.push((self.text(target), value));
                            } else {
                                let names = pattern_names(part, self.content);
                                bound.extend(names.into_iter().map(|n| (n, Value::Unexplained)));
                            }
                        }
                        _ => {
                            let names = pattern_names(part, self.content);
                            bound.extend(names.into_iter().map(|n| (n, Value::Unexplained)));
                        }
                    }
                }
                bound
            }
            _ => pattern_names(name, self.content)
                .into_iter()
                .map(|name| (name, Value::Unexplained))
                .collect(),
        }
    }

    /// Declares the names of the statements of a block before any of them is
    /// read, as a function can use a name that is declared below it.
    fn hoist(&mut self, block: Node<'t>) {
        let statements: Vec<Node<'t>> = parts(block)
            .into_iter()
            .map(|statement| match statement.kind() {
                "export_statement" => statement
                    .child_by_field_name("declaration")
                    .unwrap_or(statement),
                _ => statement,
            })
            .collect();
        for &statement in &statements {
            match statement.kind() {
                "import_statement" => self.import(statement),
                "function_declaration" | "generator_function_declaration" => {
                    if let Some(name) = statement.child_by_field_name("name") {
                        let value = self.function(statement);
                        self.declare(self.text(name), value);
                    }
                }
                "class_declaration" => {
                    if let Some(name) = statement.child_by_field_name("name") {
                        self.declare(self.text(name), Value::Other);
                    }
                }
                _ => {}
            }
        }
        for statement in statements {
            if matches!(
                statement.kind(),
                "lexical_declaration" | "variable_declaration"
            ) {
                for declarator in parts(statement) {
                    if declarator.kind() == "variable_declarator" {
                        for (name, value) in self.declarator(declarator) {
                            self.declare(name, value);
                        }
                    }
                }
            }
        }
    }

    /// The parameters of a function, with the pattern of each.
    fn parameter_list(function: Node<'t>) -> Vec<(Node<'t>, Node<'t>)> {
        if let Some(only) = function.child_by_field_name("parameter") {
            return vec![(only, only)];
        }
        let Some(list) = function.child_by_field_name("parameters") else {
            return Vec::new();
        };
        parts(list)
            .into_iter()
            .filter_map(|parameter| {
                let pattern = match parameter.kind() {
                    "required_parameter" | "optional_parameter" => {
                        parameter.child_by_field_name("pattern")?
                    }
                    "assignment_pattern" => parameter.child_by_field_name("left")?,
                    _ => parameter,
                };
                // `this: T` is no parameter.
                (pattern.kind() != "this").then_some((parameter, pattern))
            })
            .collect()
    }

    /// The object of the first parameter of `function`, when it is a name.
    fn first_parameter(&mut self, function: Node<'t>) -> Option<usize> {
        if let Some(&object) = self.first_parameters.get(&function.id()) {
            return Some(object);
        }
        let (_, pattern) = Self::parameter_list(function).into_iter().next()?;
        if pattern.kind() != "identifier" {
            return None;
        }
        let object = self.new_object(self.text(pattern), None);
        self.objects[object].parameter = true;
        self.first_parameters.insert(function.id(), object);
        Some(object)
    }

    fn parameters(&mut self, function: Node<'t>) {
        for (index, (parameter, pattern)) in Self::parameter_list(function).into_iter().enumerate()
        {
            if pattern.kind() != "identifier" {
                for name in pattern_names(pattern, self.content) {
                    self.declare(name, Value::Unexplained);
                }
                continue;
            }
            let name = self.text(pattern);
            let typed = match parameter.child_by_field_name("type") {
                Some(annotation) => self.typed(annotation),
                None => Typed::Unknown,
            };
            let object = if index == 0 {
                self.first_parameter(function)
            } else {
                None
            };
            let object = match object {
                Some(object) => object,
                None => self.object_of(parameter, name, None),
            };
            self.objects[object].parameter = true;
            if let Typed::Object(framework) = typed {
                self.objects[object].made = Some(framework);
            } else if index == 0 && self.plugins.contains(&function.id()) {
                self.objects[object].made = Some(Framework::Fastify);
            }
            let value = match typed {
                Typed::Other => Value::Other,
                _ => Value::Object(object),
            };
            self.declare(name, value);
        }
    }

    // The walk.

    fn walk(&mut self, root: Node<'t>) {
        // Without recursion: a tree can nest deeper than the stack.
        let mut steps = vec![Step::Enter(root)];
        let mut cursor = root.walk();
        while let Some(step) = steps.pop() {
            match step {
                Step::Leave(mark) => {
                    while self.declared.len() > mark {
                        if let Some(name) = self.declared.pop()
                            && let Some(values) = self.names.get_mut(name)
                        {
                            values.pop();
                        }
                    }
                }
                Step::Enter(node) => {
                    self.enter(node, &mut steps);
                    let children: Vec<Node<'t>> = node.named_children(&mut cursor).collect();
                    steps.extend(children.into_iter().rev().map(Step::Enter));
                }
            }
        }
    }

    fn enter(&mut self, node: Node<'t>, steps: &mut Vec<Step<'t>>) {
        let mark = self.declared.len();
        match node.kind() {
            "program" | "statement_block" => {
                steps.push(Step::Leave(mark));
                self.hoist(node);
            }
            kind if is_function(kind) => {
                steps.push(Step::Leave(mark));
                self.parameters(node);
            }
            "for_statement" => steps.push(Step::Leave(mark)),
            "for_in_statement" => {
                steps.push(Step::Leave(mark));
                if let Some(left) = node.child_by_field_name("left") {
                    for name in pattern_names(left, self.content) {
                        self.declare(name, Value::Unexplained);
                    }
                }
            }
            "catch_clause" => {
                steps.push(Step::Leave(mark));
                if let Some(parameter) = node.child_by_field_name("parameter") {
                    for name in pattern_names(parameter, self.content) {
                        self.declare(name, Value::Unexplained);
                    }
                }
            }
            "variable_declarator" => {
                for (name, value) in self.declarator(node) {
                    self.assign(name, value);
                }
            }
            "export_statement" => {
                if node
                    .parent()
                    .is_some_and(|parent| parent.kind() == "program")
                {
                    self.exported(node);
                }
            }
            "assignment_expression" => {
                self.export_assignment(node);
                let left = node.child_by_field_name("left");
                let right = node.child_by_field_name("right");
                if let (Some(left), Some(right)) = (left, right)
                    && left.kind() == "identifier"
                {
                    // A name that is bound again is not followed to a file.
                    let value = match self.eval(right, 0) {
                        Value::Imported(_) => Value::Unexplained,
                        value => value,
                    };
                    self.assign(self.text(left), value);
                }
            }
            "call_expression" => self.call(node),
            _ => {}
        }
    }

    // Exports.

    fn exported_value(&mut self, node: Node<'t>) -> Value {
        match node.kind() {
            "identifier" | "shorthand_property_identifier" => {
                self.lookup(self.text(node)).unwrap_or(Value::Unexplained)
            }
            _ => self.eval(node, 0),
        }
    }

    fn export(&mut self, name: &'c str, node: Node<'t>) {
        let value = self.exported_value(node);
        self.exports.push((name, value));
    }

    /// The names of an `export` statement. A re-export is not followed.
    fn exported(&mut self, statement: Node<'t>) {
        if statement.child_by_field_name("source").is_some() {
            return;
        }
        let mut cursor = statement.walk();
        let default = statement
            .children(&mut cursor)
            .any(|child| matches!(child.kind(), "default" | "="));
        if let Some(declaration) = statement.child_by_field_name("declaration") {
            match declaration.kind() {
                "function_declaration" | "generator_function_declaration" => {
                    let name = declaration
                        .child_by_field_name("name")
                        .map(|name| self.text(name));
                    if let Some(name) = if default { Some("default") } else { name } {
                        let value = self.function(declaration);
                        self.exports.push((name, value));
                    }
                }
                "lexical_declaration" | "variable_declaration" => {
                    for declarator in parts(declaration) {
                        if let Some(name) = declarator
                            .child_by_field_name("name")
                            .filter(|name| name.kind() == "identifier")
                        {
                            self.export(self.text(name), name);
                        }
                    }
                }
                _ => {}
            }
        } else if let Some(value) = statement.child_by_field_name("value") {
            self.export("default", value);
        } else if default {
            // `export = x`.
            if let Some(&value) = parts(statement).first() {
                self.export("default", value);
            }
        } else {
            for clause in parts(statement) {
                if clause.kind() != "export_clause" {
                    continue;
                }
                for specifier in parts(clause) {
                    let Some(name) = specifier.child_by_field_name("name") else {
                        continue;
                    };
                    let alias = specifier.child_by_field_name("alias").unwrap_or(name);
                    self.export(self.text(alias), name);
                }
            }
        }
    }

    /// `module.exports = x`, `module.exports.a = x` and `exports.a = x` as a
    /// statement of the file.
    fn export_assignment(&mut self, node: Node<'t>) {
        let mut above = node.parent();
        while let Some(outer) = above.filter(|outer| outer.kind() == "assignment_expression") {
            above = outer.parent();
        }
        let top = above
            .filter(|statement| statement.kind() == "expression_statement")
            .and_then(|statement| statement.parent())
            .is_some_and(|parent| parent.kind() == "program");
        if !top {
            return;
        }
        let Some(left) = node
            .child_by_field_name("left")
            .filter(|left| left.kind() == "member_expression")
        else {
            return;
        };
        let (Some(object), Some(property), Some(mut right)) = (
            left.child_by_field_name("object"),
            left.child_by_field_name("property"),
            node.child_by_field_name("right"),
        ) else {
            return;
        };
        while right.kind() == "assignment_expression" {
            let Some(inner) = right.child_by_field_name("right") else {
                return;
            };
            right = inner;
        }
        let (object, property) = (self.text(object), self.text(property));
        if (object, property) == ("module", "exports") {
            if right.kind() != "object" {
                self.export("default", right);
            } else if let Some(members) = self.members(right) {
                for (name, value) in members {
                    self.export(name, value);
                }
            }
        } else if matches!(object, "exports" | "module.exports") {
            self.export(property, right);
        }
    }

    // Mounts of other files.

    /// What `node` imports from a file of the project, when it is used as a
    /// router or a plugin.
    fn imported_item(&mut self, node: Node<'t>) -> Option<usize> {
        let node = unwrapped(node);
        let named = match node.kind() {
            "identifier" | "member_expression" => true,
            "call_expression" => node
                .child_by_field_name("function")
                .is_some_and(|function| self.text(function) == "require"),
            _ => false,
        };
        if !named {
            return None;
        }
        match self.eval(node, 0) {
            Value::Imported(import) => Some(import),
            _ => None,
        }
    }

    /// Also `import("./x")`, which `register` takes.
    fn imported_plugin(&mut self, node: Node<'t>) -> Option<usize> {
        let import = node.kind() == "call_expression"
            && node
                .child_by_field_name("function")
                .is_some_and(|function| function.kind() == "import");
        if !import {
            return self.imported_item(node);
        }
        let module = call_arguments(node)
            .first()
            .and_then(|argument| self.literal(*argument))
            .filter(|module| is_local(module))?;
        match self.imported(module, None) {
            Value::Imported(import) => Some(import),
            _ => None,
        }
    }

    /// The object that `node` names, for a call on it.
    fn target(&mut self, node: Node<'t>, depth: usize) -> Option<(usize, &'c str)> {
        let node = unwrapped(node);
        match node.kind() {
            "identifier" => {
                let name = self.text(node);
                match self.lookup(name) {
                    Some(Value::Object(object)) => Some((object, name)),
                    Some(Value::Unexplained | Value::Imported(_)) | None => {
                        Some((self.free_object(name), name))
                    }
                    _ => None,
                }
            }
            "call_expression" if depth < MAX_CHAIN => {
                // These give the object back. `app.get("title")` does not.
                let (object, property) = member_call(node)?;
                let property = self.text(property);
                if !matches!(property, "withTypeProvider" | "register" | "use")
                    && !(METHODS.contains(&property) && call_arguments(node).len() > 1)
                {
                    return None;
                }
                self.target(object, depth + 1)
            }
            _ => None,
        }
    }

    fn call(&mut self, call: Node<'t>) {
        let Some(function) = call.child_by_field_name("function") else {
            return;
        };
        if function.kind() == "identifier" && self.text(function) == "require" {
            self.call_value(call, 0);
            return;
        }
        let Some((object, property)) = member_call(call) else {
            return;
        };
        match self.text(property) {
            "use" => self.used(object, call),
            "register" => self.registered(object, call),
            "route" => self.route_object(object, call),
            method if METHODS.contains(&method) => self.method_route(object, method, call),
            _ => {}
        }
    }

    /// The routers that `x.use(path, .., router)` mounts.
    fn used(&mut self, object: Node<'t>, call: Node<'t>) {
        let arguments = call_arguments(call);
        let mut routers = Vec::new();
        let mut imported = Vec::new();
        for &argument in &arguments {
            let items = match argument.kind() {
                "array" => parts(argument),
                _ => vec![argument],
            };
            for item in items {
                if item.kind() == "identifier"
                    && let Some(Value::Object(router)) = self.lookup(self.text(item))
                    && self.objects[router].made == Some(Framework::Express)
                {
                    routers.push((item.id(), router));
                } else if let Some(import) = self.imported_item(item) {
                    imported.push((item.id(), import));
                }
            }
        }
        let Some(&first) = arguments.first() else {
            return;
        };
        if routers.is_empty() && imported.is_empty() {
            return;
        }
        // Without a path: the router alone, or routers and functions written in
        // place. A name or a call before the router can be a path.
        let prefix = if arguments.len() == 1
            || routers.iter().any(|(node, _)| *node == first.id())
            || function_value(first).is_some()
        {
            Some(String::new())
        } else {
            self.literal(first).map(str::to_string)
        };
        let object = unwrapped(object);
        let parent = match object.kind() {
            "identifier" | "call_expression" => self
                .target(object, 0)
                .map_or(Parent::Unknown, |(parent, _)| Parent::Object(parent)),
            _ => Parent::Nameless,
        };
        // `this.router` can be a router that is mounted elsewhere.
        let above = match parent {
            Parent::Nameless if !self.names_an_app(object) => Parent::Unknown,
            parent => parent,
        };
        for &(node, import) in &imported {
            let prefix = if arguments.len() == 1
                || node == first.id()
                || routers.iter().any(|(node, _)| *node == first.id())
                || function_value(first).is_some()
            {
                Some(String::new())
            } else {
                self.literal(first).map(str::to_string)
            };
            self.links.push(Link {
                parent: above,
                register: false,
                import,
                prefix,
            });
        }
        for (_, router) in routers {
            self.objects[router].mounts.push(Mount {
                parent,
                register: false,
                prefix: prefix.clone(),
            });
        }
    }

    /// Whether the last name of `node` is that of an app.
    fn names_an_app(&self, node: Node<'_>) -> bool {
        let written = self.text(node);
        let last = written.rsplit('.').next().unwrap_or(written);
        APP_NAMES.contains(&last)
    }

    fn registered(&mut self, object: Node<'t>, call: Node<'t>) {
        let arguments = call_arguments(call);
        let Some(&plugin) = arguments.first() else {
            return;
        };
        if let Some(import) = self.imported_plugin(plugin) {
            let parent = match self.target(object, 0) {
                Some((parent, _)) => Parent::Object(parent),
                None => Parent::Nameless,
            };
            let prefix = match (parent, arguments.get(1)) {
                (Parent::Object(_), None) => Some(String::new()),
                (Parent::Object(_), Some(&options)) => self.register_prefix(options),
                _ => None,
            };
            self.links.push(Link {
                parent,
                register: true,
                import,
                prefix,
            });
            return;
        }
        let function = match function_value(plugin) {
            Some(written) => Some(written),
            None => match self.eval(plugin, 0) {
                Value::Function(id) => self.functions.get(&id).copied(),
                _ => None,
            },
        };
        let Some(instance) = function.and_then(|function| self.first_parameter(function)) else {
            return;
        };
        let parent = match self.target(object, 0) {
            Some((parent, _)) => Parent::Object(parent),
            None => Parent::Nameless,
        };
        let prefix = match (parent, arguments.get(1)) {
            (Parent::Object(_), None) => Some(String::new()),
            (Parent::Object(_), Some(&options)) => self.register_prefix(options),
            _ => None,
        };
        self.objects[instance].mounts.push(Mount {
            parent,
            register: true,
            prefix,
        });
    }

    fn register_prefix(&self, options: Node<'t>) -> Option<String> {
        let options = uncast(options);
        if options.kind() != "object" {
            return None;
        }
        let members = self.members(options)?;
        match members.iter().rev().find(|(key, _)| *key == "prefix") {
            None => Some(String::new()),
            Some((_, value)) => self.literal(*value).map(str::to_string),
        }
    }

    /// The keys and values of an object written out, `None` when a spread or a
    /// computed key can give any of them. A method is its own value.
    fn members(&self, object: Node<'t>) -> Option<Vec<(&'c str, Node<'t>)>> {
        let mut members = Vec::new();
        for part in parts(object) {
            let (key, value) = match part.kind() {
                "pair" => (
                    part.child_by_field_name("key")?,
                    part.child_by_field_name("value")?,
                ),
                "shorthand_property_identifier" => (part, part),
                "method_definition" => (part.child_by_field_name("name")?, part),
                _ => return None,
            };
            let key = match key.kind() {
                "property_identifier" | "shorthand_property_identifier" => self.text(key),
                "string" => self.literal(key)?,
                _ => return None,
            };
            members.push((key, value));
        }
        Some(members)
    }

    /// A name is itself, `a.b` and `a.b.bind(a)` are `b`; nothing else is named.
    fn handler(&self, node: Node<'t>) -> Handler<'c> {
        if node.kind() == "method_definition" {
            // A method is no expression on its own.
            return Handler {
                name: ANONYMOUS,
                text: format!("{{ {} }}", self.text(node)),
            };
        }
        let property = |member: Node<'t>| {
            member
                .child_by_field_name("property")
                .filter(|property| property.kind() == "property_identifier")
                .map(|property| self.text(property))
        };
        let value = uncast(node);
        let name = match value.kind() {
            "identifier" | "shorthand_property_identifier" => {
                let name = self.text(value);
                (self.lookup(name) != Some(Value::Data)).then_some(name)
            }
            "member_expression" => property(value),
            "call_expression" => member_call(value)
                .filter(|(object, method)| {
                    self.text(*method) == "bind" && object.kind() == "member_expression"
                })
                .and_then(|(object, _)| property(object)),
            _ => None,
        };
        Handler {
            name: name.unwrap_or(ANONYMOUS),
            text: self.text(node).to_string(),
        }
    }

    /// The handler in the options of a Fastify route.
    fn option_handler(&self, options: Node<'t>) -> Option<Handler<'c>> {
        let Some(members) = self.members(options) else {
            return Some(Handler {
                name: ANONYMOUS,
                text: self.text(options).to_string(),
            });
        };
        members
            .iter()
            .rev()
            .find(|(key, _)| *key == "handler")
            .map(|(_, value)| self.handler(*value))
    }

    /// The paths that `node` writes out.
    fn paths(&self, node: Node<'t>) -> Vec<&'c str> {
        match node.kind() {
            "array" => parts(node)
                .into_iter()
                .filter_map(|item| self.literal(item))
                .collect(),
            _ => self.literal(node).into_iter().collect(),
        }
    }

    /// The object and the path of `x.route(path).get(..)` that `node` continues.
    fn route_chain(&self, mut node: Node<'t>) -> Option<(Node<'t>, Node<'t>)> {
        for _ in 0..MAX_CHAIN {
            let (object, property) = member_call(unwrapped(node))?;
            let property = self.text(property);
            if property == "route" {
                let arguments = call_arguments(unwrapped(node));
                return match arguments[..] {
                    [path] => Some((object, path)),
                    _ => None,
                };
            }
            if !METHODS.contains(&property) {
                return None;
            }
            node = object;
        }
        None
    }

    fn method_route(&mut self, object: Node<'t>, method: &str, call: Node<'t>) {
        let arguments = call_arguments(call);
        let (object, paths, handlers, only) = match self.route_chain(object) {
            Some((base, path)) => (
                base,
                self.paths(path),
                &arguments[..],
                Some(Framework::Express),
            ),
            None => match arguments.split_first() {
                Some((path, handlers)) => (object, self.paths(*path), handlers, None),
                None => return,
            },
        };
        // `app.get("title")` reads a setting.
        let Some(&last) = handlers.last() else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        let Some((object, variable)) = self.target(object, 0) else {
            return;
        };
        let options = uncast(last);
        let options = (options.kind() == "object").then(|| self.option_handler(options));
        let handler = match last.kind() {
            "array" => match parts(last).last() {
                Some(&element) => self.handler(element),
                None => return,
            },
            _ => self.handler(last),
        };
        let method = match method {
            "all" => "ANY".to_string(),
            method => method.to_ascii_uppercase(),
        };
        self.pending.push(Pending {
            object,
            variable,
            only,
            methods: vec![method],
            paths,
            handler,
            options,
            arguments: handlers
                .iter()
                .map(|handler| self.text(*handler).to_string())
                .collect(),
            at: last.start_byte(),
        });
    }

    /// Fastify's `route({ method, url, handler })`.
    fn route_object(&mut self, object: Node<'t>, call: Node<'t>) {
        let arguments = call_arguments(call);
        let [options] = arguments[..] else {
            return;
        };
        let options = uncast(options);
        if options.kind() != "object" {
            return;
        }
        let Some(members) = self.members(options) else {
            return;
        };
        let value = |wanted: &str| {
            members
                .iter()
                .rev()
                .find(|(key, _)| *key == wanted)
                .map(|(_, value)| *value)
        };
        let (Some(method), Some(url), Some(handler)) = (
            value("method"),
            value("url").or_else(|| value("path")),
            value("handler"),
        ) else {
            return;
        };
        let written = match method.kind() {
            "array" => parts(method),
            _ => vec![method],
        };
        let mut methods: Vec<String> = Vec::new();
        for method in written {
            let Some(method) = self
                .literal(method)
                .filter(|m| !m.is_empty() && m.chars().all(|c| c.is_ascii_alphabetic()))
            else {
                return;
            };
            let method = method.to_ascii_uppercase();
            if !methods.contains(&method) {
                methods.push(method);
            }
        }
        let Some(url) = self.literal(url) else {
            return;
        };
        let Some((object, variable)) = self.target(object, 0) else {
            return;
        };
        let registered = members
            .iter()
            .filter(|(key, _)| !matches!(*key, "method" | "url" | "path"))
            .map(|(key, value)| match value.kind() {
                "method_definition" => self.text(*value).to_string(),
                _ if *key == "handler" => self.text(*value).to_string(),
                _ => format!("{key}: {}", self.text(*value)),
            })
            .collect();
        let handler = self.handler(handler);
        self.pending.push(Pending {
            object,
            variable,
            only: Some(Framework::Fastify),
            methods,
            paths: vec![url],
            handler,
            options: None,
            arguments: registered,
            at: call.start_byte(),
        });
    }

    // The rows.

    /// What a name means that the file does not explain.
    fn default_framework(&self, name: &str) -> Option<Framework> {
        let fastify_file = self.imports_fastify && !self.imports_express;
        match name {
            "app" | "router" if fastify_file => Some(Framework::Fastify),
            "app" | "router" => Some(Framework::Express),
            "fastify" => Some(Framework::Fastify),
            "server" if fastify_file => Some(Framework::Fastify),
            _ => None,
        }
    }

    fn framework(
        &self,
        object: usize,
        known: &mut HashMap<usize, Option<Framework>>,
        depth: usize,
    ) -> Option<Framework> {
        let this = &self.objects[object];
        if this.made.is_some() {
            return this.made;
        }
        if let Some(&framework) = known.get(&object) {
            return framework;
        }
        // Stands while the parents are read, so a circle ends.
        let default = self.default_framework(this.name);
        known.insert(object, default);
        let registered = depth < MAX_CHAIN
            && this.mounts.iter().any(|mount| match mount.parent {
                Parent::Object(parent) if mount.register => {
                    self.framework(parent, known, depth + 1) == Some(Framework::Fastify)
                }
                _ => false,
            });
        let framework = if registered {
            Some(Framework::Fastify)
        } else {
            default
        };
        known.insert(object, framework);
        framework
    }

    /// The whole prefix that this file gives the object: empty when it has
    /// none, `None` when it cannot be told.
    fn prefix(
        &self,
        object: usize,
        frameworks: &mut HashMap<usize, Option<Framework>>,
        known: &mut HashMap<usize, Option<String>>,
        depth: usize,
    ) -> Option<String> {
        if let Some(prefix) = known.get(&object) {
            return prefix.clone();
        }
        if depth > MAX_CHAIN {
            return None;
        }
        // Stands while the parents are read, so a circle ends without a prefix.
        known.insert(object, None);
        let prefix = self.read_prefix(object, frameworks, known, depth);
        known.insert(object, prefix.clone());
        prefix
    }

    fn read_prefix(
        &self,
        object: usize,
        frameworks: &mut HashMap<usize, Option<Framework>>,
        known: &mut HashMap<usize, Option<String>>,
        depth: usize,
    ) -> Option<String> {
        let fastify = self.framework(object, frameworks, 0) == Some(Framework::Fastify);
        let mut mounted: Option<String> = None;
        for mount in &self.objects[object].mounts {
            if mount.register != fastify {
                continue;
            }
            let front = match mount.parent {
                Parent::Object(parent) => {
                    if mount.register
                        && self.framework(parent, frameworks, 0) != Some(Framework::Fastify)
                    {
                        continue;
                    }
                    self.prefix(parent, frameworks, known, depth + 1)?
                }
                Parent::Nameless => String::new(),
                Parent::Unknown => return None,
            };
            let here = join_prefix(&front, mount.prefix.as_deref()?);
            if mounted.as_ref().is_some_and(|other| *other != here) {
                return None;
            }
            mounted = Some(here);
        }
        Some(mounted.unwrap_or_default())
    }

    /// The name under which `value` leaves the file, when there is one such
    /// export only.
    fn export_name(&self, value: Value) -> Option<&'c str> {
        let mut names = self.exports.iter().filter(|(_, other)| *other == value);
        let (name, _) = names.next()?;
        let twice = names.next().is_some()
            || self
                .exports
                .iter()
                .filter(|(other, _)| other == name)
                .count()
                > 1;
        (!twice).then_some(*name)
    }

    /// The top of an object that this file mounts nowhere.
    fn unmounted(&self, object: usize) -> Top<'c> {
        let this = &self.objects[object];
        let mut name = self.export_name(Value::Object(object));
        // A Fastify plugin leaves the file as the function that gets it.
        if name.is_none() && this.made != Some(Framework::Express) {
            name = self
                .first_parameters
                .iter()
                .filter(|(_, first)| **first == object)
                .find_map(|(function, _)| self.export_name(Value::Function(*function)));
        }
        if name.is_some() {
            return Some((name, String::new()));
        }
        let app = !this.router
            && (this.parameter
                || (this.made.is_some() && !this.only_typed)
                || APP_NAMES.contains(&this.name));
        app.then(|| (None, String::new()))
    }

    /// Follows the mounts of this file upwards, by the rules of `prefix`.
    fn top(
        &self,
        object: usize,
        frameworks: &mut HashMap<usize, Option<Framework>>,
        known: &mut HashMap<usize, Top<'c>>,
        depth: usize,
    ) -> Top<'c> {
        if let Some(top) = known.get(&object) {
            return top.clone();
        }
        if depth > MAX_CHAIN {
            return None;
        }
        // Stands while the parents are read, so a circle ends.
        known.insert(object, None);
        let top = self.read_top(object, frameworks, known, depth);
        known.insert(object, top.clone());
        top
    }

    fn read_top(
        &self,
        object: usize,
        frameworks: &mut HashMap<usize, Option<Framework>>,
        known: &mut HashMap<usize, Top<'c>>,
        depth: usize,
    ) -> Top<'c> {
        let fastify = self.framework(object, frameworks, 0) == Some(Framework::Fastify);
        let mut mounted: Top<'c> = None;
        for mount in &self.objects[object].mounts {
            if mount.register != fastify {
                continue;
            }
            let (router, front) = match mount.parent {
                Parent::Object(parent) => {
                    if mount.register
                        && self.framework(parent, frameworks, 0) != Some(Framework::Fastify)
                    {
                        continue;
                    }
                    self.top(parent, frameworks, known, depth + 1)?
                }
                Parent::Nameless => (None, String::new()),
                Parent::Unknown => return None,
            };
            let here = (router, join_prefix(&front, mount.prefix.as_deref()?));
            if mounted.as_ref().is_some_and(|other| *other != here) {
                return None;
            }
            mounted = Some(here);
        }
        mounted.or_else(|| self.unmounted(object))
    }

    /// The mounts of what is imported.
    fn linked_mounts(
        &self,
        frameworks: &mut HashMap<usize, Option<Framework>>,
        tops: &mut HashMap<usize, Top<'c>>,
    ) -> Vec<LinkedMount> {
        let mut mounts = Vec::new();
        for link in &self.links {
            let top = match link.parent {
                Parent::Object(parent) => {
                    // Express has no `register`, and Fastify's `use` is for
                    // middleware.
                    let other = if link.register {
                        self.objects[parent].made == Some(Framework::Express)
                    } else {
                        self.framework(parent, frameworks, 0) == Some(Framework::Fastify)
                    };
                    if other {
                        continue;
                    }
                    self.top(parent, frameworks, tops, 0)
                }
                Parent::Nameless => Some((None, String::new())),
                Parent::Unknown => None,
            };
            let (parent, prefix) = match (top, &link.prefix) {
                (Some((router, front)), Some(prefix)) => {
                    (router, Some(join_prefix(&front, prefix)))
                }
                _ => (None, None),
            };
            let import = self.imports[link.import];
            mounts.push(LinkedMount {
                parent: parent.map(str::to_string),
                module: import.module.to_string(),
                name: import.name.unwrap_or("default").to_string(),
                prefix,
                replaces: false,
            });
        }
        mounts
    }

    fn read(mut self) -> FileRoutes {
        let mut pending = std::mem::take(&mut self.pending);
        // A chain is visited from its last call.
        pending.sort_by_key(|route| route.at);
        let mut frameworks = HashMap::new();
        let mut prefixes = HashMap::new();
        let mut tops = HashMap::new();
        let mut routes = Vec::new();
        for route in pending {
            let Some(framework) = self.framework(route.object, &mut frameworks, 0) else {
                continue;
            };
            if route.only.is_some_and(|only| only != framework) {
                continue;
            }
            let handler = match (framework, route.options) {
                (Framework::Fastify, Some(Some(handler))) => handler,
                (Framework::Fastify, Some(None)) => continue,
                _ => route.handler,
            };
            let in_file = self.prefix(route.object, &mut frameworks, &mut prefixes, 0);
            let router = in_file.as_ref().and_then(|in_file| {
                let (router, prefix) = self.top(route.object, &mut frameworks, &mut tops, 0)?;
                router.filter(|_| prefix == *in_file).map(str::to_string)
            });
            let mount_prefix = in_file.filter(|prefix| !prefix.is_empty());
            let label = match framework {
                Framework::Express => "express",
                Framework::Fastify => "fastify",
            };
            let named = handler.name != ANONYMOUS;
            let dynamic = |part: &str| part.contains([':', '*']);
            for path in route.paths {
                // Fastify mounts an empty path at the prefix itself.
                let empty =
                    path.is_empty() && framework == Framework::Fastify && mount_prefix.is_some();
                if !(path.starts_with('/') || path == "*" || empty) {
                    continue;
                }
                let is_dynamic = dynamic(path) || mount_prefix.as_deref().is_some_and(dynamic);
                for method in &route.methods {
                    let call = match method.as_str() {
                        "ANY" => "all".to_string(),
                        method => method.to_ascii_lowercase(),
                    };
                    routes.push(ExtractedRoute {
                        method: method.clone(),
                        path_pattern: path.to_string(),
                        handler_name: handler.name.to_string(),
                        framework: label.to_string(),
                        route_source: "APP_METHOD".to_string(),
                        mount_prefix: mount_prefix.clone(),
                        is_dynamic,
                        route_confidence: if named { 1.0 } else { 0.5 },
                        // The handler last: `affected_flows` reads it there.
                        evidence: format!(
                            "{}.{call}(\"{path}\", {})",
                            route.variable, handler.text
                        ),
                        auth_requirements: None,
                        schema_refs: None,
                        owning_service: None,
                        consumers: None,
                        router_calls: Vec::new(),
                        arguments: route.arguments.clone(),
                        router: router.clone(),
                    });
                }
            }
        }
        let mounts = self.linked_mounts(&mut frameworks, &mut tops);
        FileRoutes { routes, mounts }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_routes_express_get() {
        let content = r#"
            import express from 'express';
            const app = express();

            app.get("/api/users", getUsers);
        "#;

        let routes = extract_routes(Path::new("a.ts"), content, &[]).unwrap();
        let route = routes
            .iter()
            .find(|r| r.path_pattern == "/api/users" && r.framework == "express")
            .expect("should find express GET /api/users route");
        assert_eq!(route.method, "GET");
        assert_eq!(route.handler_name, "getUsers");
        assert_eq!(route.route_source, "APP_METHOD");
        assert!(!route.is_dynamic);
        assert_eq!(route.route_confidence, 1.0);
    }

    #[test]
    fn test_extract_routes_express_router_post() {
        let content = r#"
            import { Router } from 'express';
            const router = Router();

            router.post("/items", createItem);
        "#;

        let routes = extract_routes(Path::new("a.ts"), content, &[]).unwrap();
        let route = routes
            .iter()
            .find(|r| r.path_pattern == "/items" && r.framework == "express")
            .expect("should find express POST /items route");
        assert_eq!(route.method, "POST");
        assert_eq!(route.handler_name, "createItem");
        assert_eq!(route.route_source, "APP_METHOD");
    }

    #[test]
    fn the_handler_is_the_last_argument() {
        for (arguments, handler) in [
            ("getUsers", "getUsers"),
            ("requireAuth, getUsers", "getUsers"),
            ("requireAuth, audit('x'), getUsers", "getUsers"),
            ("{ schema }, getUsers", "getUsers"),
            ("requireAuth, getUsers, // all of them\n", "getUsers"),
            ("requireAuth, (req, res) => res.end()", "anonymous"),
        ] {
            let content = format!("app.get('/users', {arguments});");
            let routes = extract_routes(Path::new("a.ts"), &content, &[]).unwrap();
            assert_eq!(routes.len(), 1, "{content}");
            assert_eq!(routes[0].handler_name, handler, "{content}");
            assert_eq!(routes[0].path_pattern, "/users", "{content}");
        }
        for content in ["app.get('title');", "app.get('title', /* later */);"] {
            let routes = extract_routes(Path::new("a.ts"), content, &[]).unwrap();
            assert!(routes.is_empty(), "{content}");
        }
    }

    #[test]
    fn test_extract_routes_fastify_get() {
        let content = r#"
            import Fastify from 'fastify';
            const fastify = Fastify();

            fastify.get("/health", healthCheck);
        "#;

        let routes = extract_routes(Path::new("a.ts"), content, &[]).unwrap();
        let route = routes
            .iter()
            .find(|r| r.path_pattern == "/health" && r.framework == "fastify")
            .expect("should find fastify GET /health route");
        assert_eq!(route.method, "GET");
        assert_eq!(route.handler_name, "healthCheck");
        assert_eq!(route.route_source, "APP_METHOD");
    }

    /// `METHOD prefix|path handler framework` of each row.
    fn rows(content: &str) -> Vec<String> {
        extract_routes(Path::new("a.ts"), content, &[])
            .unwrap()
            .iter()
            .map(|r| {
                format!(
                    "{} {}|{} {} {}",
                    r.method,
                    r.mount_prefix.as_deref().unwrap_or(""),
                    r.path_pattern,
                    r.handler_name,
                    r.framework
                )
            })
            .collect()
    }

    #[test]
    fn express_forms() {
        let head = "import express from 'express';\nconst app = express();\n";
        for (written, expected) in [
            ("app.get('/a', list);", &["GET |/a list express"][..]),
            ("app.head('/a', list);", &["HEAD |/a list express"]),
            ("app.options('/a', list);", &["OPTIONS |/a list express"]),
            ("app.all('/a', list);", &["ANY |/a list express"]),
            ("app.get(`/a`, list);", &["GET |/a list express"]),
            (
                "app.get(['/a', '/b'], list);",
                &["GET |/a list express", "GET |/b list express"],
            ),
            (
                "app.route('/x').get(list).post(auth, create);",
                &["GET |/x list express", "POST |/x create express"],
            ),
            (
                "app.get('/a', list).post('/b', auth, create).get('/c', list);",
                &[
                    "GET |/a list express",
                    "POST |/b create express",
                    "GET |/c list express",
                ],
            ),
            ("app.get('title').get('/a', list);", &[]),
            ("app.get('/a', users.list);", &["GET |/a list express"]),
            (
                "app.get('/a', this.users.list.bind(this.users));",
                &["GET |/a list express"],
            ),
            ("app.get('/a', [auth, list]);", &["GET |/a list express"]),
            ("app.get('/a', wrap(list));", &["GET |/a anonymous express"]),
            (
                "app.get('/a', (q, r) => r.end());",
                &["GET |/a anonymous express"],
            ),
        ] {
            assert_eq!(rows(&format!("{head}{written}")), expected, "{written}");
        }
        let found = extract_routes(Path::new("a.ts"), "app.get('/u/:id', one);", &[]).unwrap();
        assert!(found[0].is_dynamic);
        assert_eq!(found[0].route_confidence, 1.0);
    }

    #[test]
    fn fastify_forms() {
        let head = "import Fastify from 'fastify';\nconst server = Fastify();\n";
        for (written, expected) in [
            ("server.get('/a', list);", &["GET |/a list fastify"][..]),
            ("server.all('/a', list);", &["ANY |/a list fastify"]),
            (
                "server.get('/a', { schema }, list);",
                &["GET |/a list fastify"],
            ),
            (
                "server.get('/a', { handler: list });",
                &["GET |/a list fastify"],
            ),
            ("server.get('/a', { schema });", &[]),
            (
                "server.route({ method: 'GET', url: '/a', handler: list });",
                &["GET |/a list fastify"],
            ),
            (
                "server.route({ method: ['GET', 'post'], path: '/a', handler });",
                &["GET |/a handler fastify", "POST |/a handler fastify"],
            ),
            (
                "server.route({ method: 'PUT', url: '/a', async handler(q, r) {} });",
                &["PUT |/a anonymous fastify"],
            ),
            ("server.route({ method, url: '/a', handler: list });", &[]),
            (
                "server.route({ ...base, method: 'GET', url: '/a', handler: list });",
                &[],
            ),
            (
                "server.withTypeProvider<Zod>().get('/a', list);",
                &["GET |/a list fastify"],
            ),
        ] {
            assert_eq!(rows(&format!("{head}{written}")), expected, "{written}");
        }
    }

    #[test]
    fn forms_that_give_no_row() {
        for content in [
            "app.get('title');",
            "const app = new Hono(); app.get('/a', list);",
            "import { Hono } from 'hono'; const app = new Hono(); app.get('/a', list);",
            "const Koa = require('koa'); const app = new Koa(); app.get('/a', list);",
            "import axios from 'axios'; const app = axios.create(); app.get('/a', config);",
            "import axios from 'axios'; axios.get('/a', config);",
            "import request from 'supertest'; request(app).get('/a').expect(200, done);",
            "const request = require('supertest'); const app = request.agent(server); \
             app.get('/a', done);",
            "const router = new Map(); router.get('/a', other);",
            "cache.get('/a', load);",
            "server.get('/a', load);",
            "app.get(PATH, list);",
            "app.get('/a' + id, list);",
            "app.get(`/a/${id}`, list);",
            "app.get('/a\\n', list);",
            "app.get(/a.*/, list);",
            "app.route(path).get(list);",
            "app.route({ method: 'GET', url: '/a', handler: list });",
        ] {
            assert_eq!(rows(content), Vec::<String>::new(), "{content}");
        }
    }

    #[test]
    fn objects_and_imports() {
        for (content, framework) in [
            (
                "import e from 'express'; const x = e(); x.get('/a', h);",
                "express",
            ),
            (
                "import * as e from 'express'; const x = e.Router(); x.get('/a', h);",
                "express",
            ),
            (
                "import { Router as R } from 'express'; const x = new R(); x.get('/a', h);",
                "express",
            ),
            (
                "const { Router } = require('express'); const x = Router(); x.get('/a', h);",
                "express",
            ),
            (
                "const x = require('express').Router(); x.get('/a', h);",
                "express",
            ),
            (
                "import e = require('express'); let x; x = e(); x.get('/a', h);",
                "express",
            ),
            (
                "import { Express } from 'express'; function f(x: Express) { x.get('/a', h); }",
                "express",
            ),
            (
                "import express from 'express'; function f(x: express.Router) { x.get('/a', h); }",
                "express",
            ),
            (
                "function f() { x.get('/a', h); } const x = require('express')();",
                "express",
            ),
            (
                "const x = require('fastify')({ logger: true }); x.get('/a', h);",
                "fastify",
            ),
            (
                "import { fastify as f } from 'fastify'; const x = await f(); x.get('/a', h);",
                "fastify",
            ),
            (
                "function f(x: FastifyInstance) { x.get('/a', h); }",
                "fastify",
            ),
            (
                "import { FastifyPluginAsync } from 'fastify'; \
                 const p: FastifyPluginAsync = async (x) => { x.get('/a', h); };",
                "fastify",
            ),
            ("import 'x'; app.get('/a', h);", "express"),
            (
                "import { FastifyReply } from 'fastify'; app.get('/a', h);",
                "fastify",
            ),
            ("import app from './app'; app.get('/a', h);", "express"),
        ] {
            let expected = [format!("GET |/a h {framework}")];
            assert_eq!(rows(content), expected, "{content}");
        }
        let shadowed = "const users = require('express').Router(); \
                        function f(users) { users.get('/a', h); }";
        assert_eq!(rows(shadowed), Vec::<String>::new());
    }

    #[test]
    fn mount_prefixes() {
        let head = "const express = require('express'); const app = express(); \
                    const api = express.Router(); const users = express.Router(); ";
        for (written, prefix) in [
            ("app.use('/users', auth, users);", "/users"),
            (
                "app.use('/api/', api); api.use('/users', users);",
                "/api/users",
            ),
            ("app.use(users);", ""),
            ("app.use('/a', users); app.use('/a', users);", "/a"),
            ("app.use('/a', users); app.use('/b', users);", ""),
            ("app.use(base, users);", ""),
            ("app.use(`/${v}`, users);", ""),
            ("api.use('/x', users); app.use(base, api);", ""),
            ("api.use('/x', users); users.use('/y', api);", ""),
        ] {
            let content = format!("{head}users.get('/', h); {written}");
            let expected = [format!("GET {prefix}|/ h express")];
            assert_eq!(rows(&content), expected, "{written}");
        }

        let fastify = "const app = require('fastify')();\n\
            async function users(i) { i.get('/u', h); i.register(deep, { prefix: '/d' }); }\n\
            async function deep(i) { i.get('', h); }\n\
            app.register(users, { prefix: '/api' });\n\
            app.register(async (i) => { i.get('/in', h); }, { prefix: 'v1' });\n\
            app.register(async (i) => { i.get('/no', h); }, options)\n\
               .register(async (i) => { i.get('/next', h); }, { prefix: '/n' });";
        assert_eq!(
            rows(fastify),
            [
                "GET /api|/u h fastify",
                "GET /api/d| h fastify",
                "GET /v1|/in h fastify",
                "GET |/no h fastify",
                "GET /n|/next h fastify",
            ]
        );
    }

    /// `parent|module|name|prefix` of each mount.
    fn mounts(content: &str) -> Vec<String> {
        let mut found: Vec<String> = extract_file_routes(Path::new("a.ts"), content, &[])
            .unwrap()
            .mounts
            .iter()
            .map(|m| {
                format!(
                    "{}|{}|{}|{}",
                    m.parent.as_deref().unwrap_or("-"),
                    m.module,
                    m.name,
                    m.prefix.as_deref().unwrap_or("?")
                )
            })
            .collect();
        found.sort_unstable();
        found
    }

    /// The `router` of each route.
    fn routers(content: &str) -> Vec<Option<String>> {
        extract_routes(Path::new("a.ts"), content, &[])
            .unwrap()
            .into_iter()
            .map(|route| route.router)
            .collect()
    }

    #[test]
    fn mounts_of_imported_routers() {
        let head = "const express = require('express');\nconst app = express();\n";
        for (written, expected) in [
            (
                "const o = require('./o'); app.use('/o', o);",
                "-|./o|default|/o",
            ),
            ("import o from './o'; app.use('/o', o);", "-|./o|default|/o"),
            (
                "import * as o from './o'; app.use('/o', o.router);",
                "-|./o|router|/o",
            ),
            (
                "import { orders as r } from './o'; app.use(r);",
                "-|./o|orders|",
            ),
            ("app.use('/o', require('./o'));", "-|./o|default|/o"),
            (
                "const { orders } = require('./o'); app.use('/o', auth, orders);",
                "-|./o|orders|/o",
            ),
            ("import o from './o'; app.use(base, o);", "-|./o|default|?"),
            (
                "import o from './o'; const api = express.Router(); api.use('/o', o); \
                 app.use('/api', api);",
                "-|./o|default|/api/o",
            ),
            (
                "import o from './o'; export const api = express.Router(); api.use('/o', o);",
                "api|./o|default|/o",
            ),
            (
                "import o from './o'; const api = express.Router(); api.use('/o', o);",
                "-|./o|default|?",
            ),
            (
                "import o from './o'; const api = makeRouter(); api.use('/o', o);",
                "-|./o|default|?",
            ),
        ] {
            assert_eq!(mounts(&format!("{head}{written}")), [expected], "{written}");
        }
        for written in [
            "const o = require('cors'); app.use(o);",
            "import o from './o'; function f(o) { app.use('/o', o); }",
            "let o = require('./o'); o = other; app.use('/o', o);",
        ] {
            assert_eq!(mounts(&format!("{head}{written}")), [""; 0], "{written}");
        }
        let fastify = "const app = require('fastify')();\n";
        for (written, expected) in [
            (
                "app.register(require('./o'), { prefix: '/o' });",
                "-|./o|default|/o",
            ),
            (
                "app.register(import('./o'), { prefix: '/o' });",
                "-|./o|default|/o",
            ),
            ("app.register(require('./o'), options);", "-|./o|default|?"),
        ] {
            assert_eq!(
                mounts(&format!("{fastify}{written}")),
                [expected],
                "{written}"
            );
        }
    }

    #[test]
    fn the_name_under_which_a_router_leaves_its_file() {
        let head = "const router = require('express').Router();\nrouter.get('/a', h);\n";
        for (written, name) in [
            ("module.exports = router;", Some("default")),
            ("exports = module.exports = router;", Some("default")),
            ("export default router;", Some("default")),
            ("export { router as orders };", Some("orders")),
            ("module.exports = { orders: router };", Some("orders")),
            ("exports.orders = router;", Some("orders")),
            ("module.exports.orders = router;", Some("orders")),
            ("", None),
            ("module.exports = router; exports.again = router;", None),
            ("module.exports = router; module.exports = other;", None),
            ("app.use('/x', router); module.exports = router;", None),
        ] {
            let expected = [name.map(str::to_string)];
            assert_eq!(routers(&format!("{head}{written}")), expected, "{written}");
        }
        let exported = "export const orders = express.Router(); orders.get('/a', h);";
        let exported = format!("import express from 'express';\n{exported}");
        assert_eq!(routers(&exported), [Some("orders".to_string())]);
        for written in [
            "module.exports = async function (fastify) { fastify.get('/a', h); };",
            "export default async function plugin(fastify) { fastify.get('/a', h); }",
            "async function plugin(fastify) { fastify.get('/a', h); } module.exports = plugin;",
        ] {
            assert_eq!(routers(written), [Some("default".to_string())], "{written}");
        }
    }
}
