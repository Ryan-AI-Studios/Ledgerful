//! Gin and `net/http` routes, read from the syntax tree (0883). A row can be
//! missing for a form that `docs/Features.md` does not list, but it is never
//! wrong, so whatever cannot be told gives no row or no prefix.

use super::common::{collect_imports, node_text};
use crate::index::routes::ExtractedRoute;
use crate::index::symbols::Symbol;
use crate::util::text::shorten;
use miette::{IntoDiagnostic, Result};
use std::collections::{HashMap, HashSet};
use tree_sitter::{Node, Parser};

/// Gin's calls, exactly as they are written.
const GIN_METHODS: &[&str] = &[
    "GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "Any",
];
/// Names that count although the file does not say what they are.
const DEFAULT_NAMES: &[&str] = &["r", "router", "engine", "g"];
const GIN_PATH: &str = "github.com/gin-gonic/gin";
/// Routers whose calls look like those that are read here.
const OTHER_ROUTERS: &[&str] = &[
    "github.com/gorilla/mux",
    "github.com/go-chi/chi",
    "github.com/labstack/echo",
    "github.com/julienschmidt/httprouter",
    "github.com/gofiber/fiber",
];
/// A longer chain of groups gets no prefix.
const MAX_CHAIN: usize = 32;
const UNKNOWN: &str = "<unknown>";

pub fn extract_routes(content: &str, _symbols: &[Symbol]) -> Result<Vec<ExtractedRoute>> {
    let mut parser = Parser::new();
    let language = tree_sitter_go::LANGUAGE;
    parser.set_language(&language.into()).into_diagnostic()?;

    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;
    let root = tree.root_node();

    let mut file = File::new(root, content);
    // What a name is and where a group comes from can be said below its
    // routes, so the whole file is noted before the first row.
    file.declare_package(root);
    file.walk(root);
    let mut routes = file.rows();

    // Deterministic order
    routes.sort_by(|a, b| {
        a.framework
            .cmp(&b.framework)
            .then(a.method.cmp(&b.method))
            .then(a.path_pattern.cmp(&b.path_pattern))
            .then(a.handler_name.cmp(&b.handler_name))
    });

    Ok(routes)
}

/// What a written type says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Type<'c> {
    /// `*gin.Engine`, which never has a prefix.
    Engine,
    /// `*gin.RouterGroup`, `gin.IRouter` or `gin.IRoutes`.
    Group,
    Mux,
    /// A type that this file can declare.
    Local(&'c str),
    Other,
}

/// One expression that can be an object with routes.
#[derive(Debug, Clone, Copy)]
enum Source<'c> {
    Engine,
    Mux,
    Other,
    Unknown,
    /// A name that nothing in scope declares.
    Free(&'c str),
    Name(usize),
    Field(Type<'c>),
    /// A literal of a type of this file.
    Composite(&'c str),
    Group {
        base: usize,
        path: Option<&'c str>,
    },
    /// What the calls of a function give for one of its parameters.
    Param {
        function: &'c str,
        index: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Gin,
    Mux,
    /// Known as something else.
    Other,
    Unknown,
    /// Unknown, with one of the names that count for Gin.
    Default,
}

struct Binding<'c> {
    name: &'c str,
    declared: Option<Type<'c>>,
    /// Every value that the name is given.
    values: Vec<usize>,
    /// The type of this file that has the fields of the name.
    holds: Option<&'c str>,
    /// The number of open scopes where it is declared.
    depth: usize,
}

/// One call that can register a route.
struct Candidate<'c, 't> {
    object: usize,
    /// The object as written, without the route calls in front.
    written: &'c str,
    /// A name or `x.name`, on which `net/http` calls are read.
    plain: bool,
    call: usize,
    field: &'c str,
    arguments: Vec<Node<'t>>,
    gin_handler: &'c str,
    http_handler: &'c str,
}

/// What is already resolved, for each binding.
struct Memo {
    kinds: Vec<Option<Kind>>,
    prefixes: Vec<Option<Option<String>>>,
}

struct File<'c, 't> {
    content: &'c str,
    gin: Option<String>,
    http: Option<String>,
    packages: HashSet<String>,
    other_router: bool,
    /// Struct name and field name to the type of the field.
    fields: HashMap<(&'c str, &'c str), Type<'c>>,
    /// Functions with the parameters of an HTTP handler.
    handlers: HashSet<&'c str>,
    /// What a function of the file gives back: its one result, or the first of
    /// `(T, error)`.
    results: HashMap<&'c str, Type<'c>>,
    /// Functions with a parameter that gets its prefix from their calls.
    taking: HashSet<&'c str>,
    /// Those of `taking` that are also used other than by a call.
    passed_on: HashSet<&'c str>,
    /// The arguments of each call of a function in `taking`.
    calls: HashMap<&'c str, Vec<Vec<Option<usize>>>>,
    sources: Vec<Source<'c>>,
    bindings: Vec<Binding<'c>>,
    names: HashMap<&'c str, Vec<usize>>,
    scopes: Vec<Vec<&'c str>>,
    /// Source and written object of each call of a chain.
    chains: HashMap<usize, (usize, Node<'t>)>,
    callees: HashSet<usize>,
    /// Calls on whose result something is called.
    called_on: HashSet<usize>,
    candidates: Vec<Candidate<'c, 't>>,
}

fn text<'c>(node: Node, content: &'c str) -> &'c str {
    content.get(node.byte_range()).unwrap_or("")
}

/// The named children, without comments.
fn parts(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| child.kind() != "comment")
        .collect()
}

fn named_fields<'t>(node: Node<'t>, field: &str) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.children_by_field_name(field, &mut cursor)
        .filter(Node::is_named)
        .collect()
}

/// The specs of a `var`, `type` or `import` declaration.
fn specs(declaration: Node<'_>) -> Vec<Node<'_>> {
    let mut found = Vec::new();
    for child in parts(declaration) {
        if child.kind().ends_with("_list") {
            found.extend(parts(child));
        } else {
            found.push(child);
        }
    }
    found
}

fn call_arguments(call: Node<'_>) -> Vec<Node<'_>> {
    call.child_by_field_name("arguments")
        .map(parts)
        .unwrap_or_default()
}

/// The operand and the name of a call written `operand.name(..)`.
fn method_call<'c, 't>(call: Node<'t>, content: &'c str) -> Option<(Node<'t>, &'c str)> {
    let function = call
        .child_by_field_name("function")
        .filter(|function| function.kind() == "selector_expression")?;
    let operand = function.child_by_field_name("operand")?;
    let field = function.child_by_field_name("field")?;
    Some((operand, text(field, content)))
}

/// The value of a string literal that can be read as written.
fn literal<'c>(node: Node, content: &'c str) -> Option<&'c str> {
    if node.has_error() {
        return None;
    }
    let value = text(node, content);
    match node.kind() {
        "interpreted_string_literal" => {
            let value = value.strip_prefix('"')?.strip_suffix('"')?;
            (!value.contains('\\')).then_some(value)
        }
        "raw_string_literal" => value.strip_prefix('`')?.strip_suffix('`'),
        _ => None,
    }
}

fn is_method_name(method: &str) -> bool {
    !method.is_empty() && method.bytes().all(|b| b.is_ascii_uppercase())
}

/// The methods of `[]string{..}`, `None` when they cannot be told.
fn listed_methods<'c>(node: Node, content: &'c str) -> Option<Vec<&'c str>> {
    if node.kind() != "composite_literal" || node.has_error() {
        return None;
    }
    let written = node.child_by_field_name("type")?;
    if text(written, content) != "[]string" {
        return None;
    }
    let mut methods = Vec::new();
    for element in parts(node.child_by_field_name("body")?) {
        if element.kind() != "literal_element" {
            return None;
        }
        let method = literal(element.named_child(0)?, content)?;
        if !is_method_name(method) {
            return None;
        }
        if !methods.contains(&method) {
            methods.push(method);
        }
    }
    Some(methods)
}

/// The path of a group, joined as Gin does it: `path.Join`, and a trailing
/// slash of the last part stays. An engine has the empty prefix.
fn join_group(base: &str, path: &str) -> String {
    if path.is_empty() {
        return base.to_string();
    }
    let mut segments = Vec::new();
    for segment in base.split('/').chain(path.split('/')) {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            _ => segments.push(segment),
        }
    }
    let mut joined = format!("/{}", segments.join("/"));
    if path.ends_with('/') && !joined.ends_with('/') {
        joined.push('/');
    }
    joined
}

/// The name under which an import path is used when the file gives none.
fn package_name(path: &str) -> &str {
    let mut segments = path.rsplit('/');
    let last = segments.next().unwrap_or(path);
    let version = last
        .strip_prefix('v')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if version {
        segments.next().unwrap_or(last)
    } else {
        last
    }
}

/// A pattern of `ServeMux`, `[METHOD ][HOST]/[PATH]`. As in Go, everything
/// before the first space or tab is the method, any name, kept as written.
/// Without one the route is for all methods, `ANY`. The path can hold a host.
fn parse_nethttp_pattern(pattern: &str) -> (String, String) {
    if let Some((method, path)) = pattern.split_once([' ', '\t'])
        && !method.is_empty()
        && !method.contains('/')
    {
        return (method.to_string(), path.trim_start().to_string());
    }
    ("ANY".to_string(), pattern.to_string())
}

fn row(
    method: String,
    path: String,
    framework: &str,
    handler: &str,
    mount_prefix: Option<String>,
    evidence: String,
    arguments: Vec<String>,
) -> ExtractedRoute {
    let dynamic = |part: &str| part.contains(['{', '*', ':']);
    let is_dynamic = dynamic(&path) || mount_prefix.as_deref().is_some_and(dynamic);
    ExtractedRoute {
        method,
        path_pattern: path,
        handler_name: handler.to_string(),
        framework: framework.to_string(),
        route_source: "METHOD_CALL".to_string(),
        mount_prefix,
        is_dynamic,
        route_confidence: 0.95,
        evidence: shorten(&evidence, 200),
        auth_requirements: None,
        schema_refs: None,
        owning_service: None,
        consumers: None,
        router_calls: Vec::new(),
        router: None,
        arguments,
    }
}

impl<'c, 't> File<'c, 't> {
    fn new(root: Node<'t>, content: &'c str) -> Self {
        let mut file = Self {
            content,
            gin: None,
            http: None,
            packages: HashSet::new(),
            other_router: false,
            fields: HashMap::new(),
            handlers: HashSet::new(),
            results: HashMap::new(),
            taking: HashSet::new(),
            passed_on: HashSet::new(),
            calls: HashMap::new(),
            sources: Vec::new(),
            bindings: Vec::new(),
            names: HashMap::new(),
            scopes: vec![Vec::new()],
            chains: HashMap::new(),
            callees: HashSet::new(),
            called_on: HashSet::new(),
            candidates: Vec::new(),
        };
        for (alias, path) in collect_imports(root, content) {
            file.other_router |= OTHER_ROUTERS.iter().any(|router| {
                path.strip_prefix(*router)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            });
            // `collect_imports` gives the last segment where no name is written.
            let name = if path.rsplit('/').next() == Some(alias.as_str()) {
                package_name(&path).to_string()
            } else {
                alias
            };
            if path == GIN_PATH {
                file.gin = Some(name.clone());
            } else if path == "net/http" {
                file.http = Some(name.clone());
            }
            file.packages.insert(name);
        }
        file
    }

    fn type_of(&self, node: Node) -> Type<'c> {
        let pointer = node.kind() == "pointer_type";
        let inner = if pointer { node.named_child(0) } else { None };
        let node = inner.unwrap_or(node);
        match node.kind() {
            "type_identifier" => Type::Local(text(node, self.content)),
            "qualified_type" => {
                let (Some(package), Some(name)) = (
                    node.child_by_field_name("package"),
                    node.child_by_field_name("name"),
                ) else {
                    return Type::Other;
                };
                let package = Some(text(package, self.content));
                let name = text(name, self.content);
                if package == self.gin.as_deref() {
                    match (pointer, name) {
                        (true, "Engine") => Type::Engine,
                        (true, "RouterGroup") | (false, "IRouter" | "IRoutes") => Type::Group,
                        _ => Type::Other,
                    }
                } else if package == self.http.as_deref() && name == "ServeMux" {
                    Type::Mux
                } else {
                    Type::Other
                }
            }
            _ => Type::Other,
        }
    }

    /// Package variables, struct fields and functions, which can be used above
    /// where they are written.
    fn declare_package(&mut self, root: Node<'t>) {
        let content = self.content;
        for child in parts(root) {
            match child.kind() {
                "var_declaration" => {
                    for spec in specs(child) {
                        let declared = spec.child_by_field_name("type").map(|t| self.type_of(t));
                        for name in named_fields(spec, "name") {
                            self.declare(text(name, content), declared);
                        }
                    }
                }
                "type_declaration" => {
                    for spec in specs(child) {
                        self.declare_fields(spec);
                    }
                }
                "function_declaration" => self.declare_function(child),
                _ => {}
            }
        }
    }

    fn declare_fields(&mut self, spec: Node<'t>) {
        let (Some(name), Some(body)) = (
            spec.child_by_field_name("name"),
            spec.child_by_field_name("type")
                .filter(|body| body.kind() == "struct_type"),
        ) else {
            return;
        };
        let name = text(name, self.content);
        for field in parts(body).into_iter().flat_map(parts) {
            let Some(written) = field.child_by_field_name("type") else {
                continue;
            };
            let kind = self.type_of(written);
            for field_name in named_fields(field, "name") {
                self.fields
                    .insert((name, text(field_name, self.content)), kind);
            }
        }
    }

    fn declare_function(&mut self, function: Node<'t>) {
        let (Some(name), Some(list)) = (
            function.child_by_field_name("name"),
            function.child_by_field_name("parameters"),
        ) else {
            return;
        };
        let name = text(name, self.content);
        if let Some(result) = function.child_by_field_name("result")
            && function.child_by_field_name("type_parameters").is_none()
        {
            let written = if result.kind() == "parameter_list" {
                let types: Vec<Node> = parts(result)
                    .into_iter()
                    .filter_map(|result| result.child_by_field_name("type"))
                    .collect();
                match types[..] {
                    [only] => Some(only),
                    [first, last] if text(last, self.content) == "error" => Some(first),
                    _ => None,
                }
            } else {
                Some(result)
            };
            if let Some(written) = written {
                let given = self.type_of(written);
                self.results.insert(name, given);
            }
        }
        let types: Vec<&str> = parts(list)
            .into_iter()
            .filter_map(|parameter| parameter.child_by_field_name("type"))
            .map(|written| text(written, self.content))
            .collect();
        if let Some(http) = self.http.as_deref()
            && types.len() == 2
            && types[0] == format!("{http}.ResponseWriter")
            && types[1] == format!("*{http}.Request")
            && parts(list)
                .iter()
                .all(|parameter| named_fields(*parameter, "name").len() <= 1)
        {
            self.handlers.insert(name);
        }
        let takes_group = parts(list).into_iter().any(|parameter| {
            parameter
                .child_by_field_name("type")
                .is_some_and(|written| self.type_of(written) == Type::Group)
        });
        if takes_group {
            self.taking.insert(name);
        }
    }

    fn declare(&mut self, name: &'c str, declared: Option<Type<'c>>) -> usize {
        let id = self.bindings.len();
        let holds = match declared {
            Some(Type::Local(local)) => Some(local),
            _ => None,
        };
        self.bindings.push(Binding {
            name,
            declared,
            values: Vec::new(),
            holds,
            depth: self.scopes.len(),
        });
        if name != "_" {
            self.names.entry(name).or_default().push(id);
            if let Some(scope) = self.scopes.last_mut() {
                scope.push(name);
            }
        }
        id
    }

    fn lookup(&self, name: &str) -> Option<usize> {
        self.names.get(name).and_then(|ids| ids.last()).copied()
    }

    fn give(&mut self, binding: usize, source: usize) {
        if let Source::Composite(local) = self.sources[source] {
            self.bindings[binding].holds = Some(local);
        }
        self.bindings[binding].values.push(source);
    }

    fn push(&mut self, source: Source<'c>) -> usize {
        self.sources.push(source);
        self.sources.len() - 1
    }

    /// One walk in source order, so a use sees the declaration before it in a
    /// block around it.
    fn walk(&mut self, root: Node<'t>) {
        let mut cursor = root.walk();
        loop {
            self.enter(cursor.node(), cursor.field_name());
            if cursor.goto_first_child() {
                continue;
            }
            loop {
                self.leave(cursor.node());
                if cursor.goto_next_sibling() {
                    break;
                }
                if !cursor.goto_parent() {
                    return;
                }
            }
        }
    }

    fn opens_scope(kind: &str) -> bool {
        matches!(
            kind,
            "function_declaration"
                | "method_declaration"
                | "func_literal"
                | "block"
                | "if_statement"
                | "for_statement"
                | "expression_switch_statement"
                | "type_switch_statement"
                | "select_statement"
                | "expression_case"
                | "type_case"
                | "default_case"
                | "communication_case"
        )
    }

    fn enter(&mut self, node: Node<'t>, field: Option<&str>) {
        if Self::opens_scope(node.kind()) {
            self.scopes.push(Vec::new());
        }
        match node.kind() {
            "function_declaration" | "method_declaration" | "func_literal" => {
                self.parameters(node);
            }
            "type_switch_statement" => {
                if let Some(alias) = node.child_by_field_name("alias") {
                    for name in parts(alias) {
                        let binding = self.declare(text(name, self.content), None);
                        let other = self.push(Source::Other);
                        self.give(binding, other);
                    }
                }
            }
            "call_expression" => self.call(node),
            "identifier" => {
                let name = text(node, self.content);
                if field != Some("name")
                    && self.taking.contains(name)
                    && !self.callees.contains(&node.id())
                    && self.lookup(name).is_none()
                {
                    self.passed_on.insert(name);
                }
            }
            _ => {}
        }
    }

    /// Declarations take effect here, after what they are given was read.
    fn leave(&mut self, node: Node<'t>) {
        match node.kind() {
            "var_spec" => self.variables(node),
            "short_var_declaration" | "range_clause" | "receive_statement" => {
                self.assignment(node, true);
            }
            "assignment_statement"
                if node
                    .child_by_field_name("operator")
                    .is_some_and(|operator| operator.kind() == "=") =>
            {
                self.assignment(node, false);
            }
            _ => {}
        }
        if Self::opens_scope(node.kind())
            && let Some(scope) = self.scopes.pop()
        {
            for name in scope {
                if let Some(ids) = self.names.get_mut(name) {
                    ids.pop();
                }
            }
        }
    }

    fn parameters(&mut self, function: Node<'t>) {
        let content = self.content;
        // Only a plain function has calls that can be found by its name.
        let called = function
            .child_by_field_name("name")
            .filter(|_| function.kind() == "function_declaration")
            .map(|name| text(name, content));
        for field in ["receiver", "parameters", "result"] {
            let Some(list) = function
                .child_by_field_name(field)
                .filter(|list| list.kind() == "parameter_list")
            else {
                continue;
            };
            let mut index = 0;
            for parameter in parts(list) {
                let variadic = parameter.kind() == "variadic_parameter_declaration";
                let declared = parameter.child_by_field_name("type").map(|written| {
                    if variadic {
                        Type::Other
                    } else {
                        self.type_of(written)
                    }
                });
                let names = named_fields(parameter, "name");
                if names.is_empty() {
                    index += 1;
                }
                for name in names {
                    let binding = self.declare(text(name, content), declared);
                    if let Some(function) = called
                        && field == "parameters"
                        && declared == Some(Type::Group)
                    {
                        let source = self.push(Source::Param { function, index });
                        self.give(binding, source);
                    }
                    index += 1;
                }
            }
        }
    }

    fn variables(&mut self, spec: Node<'t>) {
        let declared = spec.child_by_field_name("type").map(|t| self.type_of(t));
        let values = spec
            .child_by_field_name("value")
            .map(parts)
            .unwrap_or_default();
        let sources: Vec<Option<usize>> = values.iter().map(|v| self.value(*v)).collect();
        let names = named_fields(spec, "name");
        for (position, name) in names.iter().enumerate() {
            let name = text(*name, self.content);
            let binding = match self.lookup(name).filter(|_| self.scopes.len() == 1) {
                Some(binding) => binding,
                None => self.declare(name, declared),
            };
            // `a, b := f()` gives each name what the call gives.
            if let Some(Some(source)) = sources.get(position).or(sources.first()) {
                self.give(binding, *source);
            }
        }
    }

    fn assignment(&mut self, node: Node<'t>, declares: bool) {
        let (Some(left), Some(right)) = (
            node.child_by_field_name("left"),
            node.child_by_field_name("right"),
        ) else {
            return;
        };
        let values = if right.kind() == "expression_list" {
            parts(right)
        } else {
            Vec::new()
        };
        // A range or receive gives values that the file does not say.
        let said = matches!(
            node.kind(),
            "short_var_declaration" | "assignment_statement"
        );
        // `range_clause` and `receive_statement` can also use `=`.
        let declares = declares && (said || text(node, self.content).contains(":="));
        let sources: Vec<Option<usize>> = if said {
            values.iter().map(|v| self.value(*v)).collect()
        } else {
            vec![Some(self.push(Source::Unknown))]
        };
        for (position, target) in parts(left).into_iter().enumerate() {
            if target.kind() != "identifier" {
                continue;
            }
            let name = text(target, self.content);
            if name == "_" {
                continue;
            }
            let found = self.lookup(name);
            let binding = match found {
                Some(binding) if !declares => binding,
                // `:=` of a name of the same scope gives it a second value.
                Some(binding) if self.bindings[binding].depth == self.scopes.len() => binding,
                None if !declares => {
                    // A package variable of another file.
                    let binding = self.bindings.len();
                    self.bindings.push(Binding {
                        name,
                        declared: None,
                        values: Vec::new(),
                        holds: None,
                        depth: 1,
                    });
                    self.names.entry(name).or_default().insert(0, binding);
                    binding
                }
                _ => self.declare(name, None),
            };
            if let Some(Some(source)) = sources.get(position).or(sources.first()) {
                self.give(binding, *source);
            }
        }
    }

    /// The source of a value, `None` for `nil`, which says nothing.
    fn value(&mut self, expression: Node<'t>) -> Option<usize> {
        (expression.kind() != "nil").then(|| self.source(expression).0)
    }

    /// The source of an expression and the part of it that names the object.
    fn source(&mut self, expression: Node<'t>) -> (usize, Node<'t>) {
        let content = self.content;
        let mut node = expression;
        // The calls of the chain from the outside in, with the path of a group.
        let mut steps: Vec<(Node<'t>, Option<Option<&'c str>>)> = Vec::new();
        let (mut source, mut written) = loop {
            if node.kind() == "parenthesized_expression"
                && let Some(inner) = node.named_child(0)
            {
                node = inner;
                continue;
            }
            if node.kind() == "call_expression" {
                if let Some(&known) = self.chains.get(&node.id()) {
                    break known;
                }
                if let Some((operand, field)) = method_call(node, content) {
                    if field == "Group" {
                        let path = call_arguments(node)
                            .first()
                            .and_then(|path| literal(*path, content));
                        steps.push((node, Some(path)));
                        node = operand;
                        continue;
                    }
                    // A route call of Gin gives back the object it is on, and
                    // so does `Use`.
                    if GIN_METHODS.contains(&field) || matches!(field, "Handle" | "Match" | "Use") {
                        steps.push((node, None));
                        node = operand;
                        continue;
                    }
                }
            }
            let leaf = self.leaf(node);
            break (self.push(leaf), node);
        };
        for (call, group) in steps.into_iter().rev() {
            if let Some(path) = group {
                source = self.push(Source::Group { base: source, path });
                written = call;
            }
            self.chains.insert(call.id(), (source, written));
        }
        (source, written)
    }

    fn is_package(&self, node: Node, name: Option<&str>) -> bool {
        let written = text(node, self.content);
        node.kind() == "identifier" && Some(written) == name && self.lookup(written).is_none()
    }

    fn leaf(&self, node: Node<'t>) -> Source<'c> {
        let content = self.content;
        match node.kind() {
            "identifier" => {
                let name = text(node, content);
                match self.lookup(name) {
                    Some(binding) => Source::Name(binding),
                    None if self.http.as_deref() == Some(name) => Source::Mux,
                    None if self.packages.contains(name) => Source::Other,
                    None => Source::Free(name),
                }
            }
            "selector_expression" => {
                let (Some(operand), Some(field)) = (
                    node.child_by_field_name("operand"),
                    node.child_by_field_name("field"),
                ) else {
                    return Source::Unknown;
                };
                let (name, field) = (text(operand, content), text(field, content));
                if operand.kind() != "identifier" {
                    Source::Unknown
                } else if let Some(binding) = self.lookup(name) {
                    self.bindings[binding]
                        .holds
                        .and_then(|holds| self.fields.get(&(holds, field)))
                        .map_or(Source::Unknown, |kind| Source::Field(*kind))
                } else if self.http.as_deref() == Some(name) && field == "DefaultServeMux" {
                    Source::Mux
                } else if self.packages.contains(name) {
                    Source::Other
                } else {
                    Source::Unknown
                }
            }
            "call_expression" => match method_call(node, content) {
                Some((operand, "Default" | "New"))
                    if self.is_package(operand, self.gin.as_deref()) =>
                {
                    Source::Engine
                }
                Some((operand, "NewServeMux"))
                    if self.is_package(operand, self.http.as_deref()) =>
                {
                    Source::Mux
                }
                Some((operand, _))
                    if self.packages.contains(text(operand, content))
                        && self.lookup(text(operand, content)).is_none() =>
                {
                    Source::Other
                }
                _ => self.given_by(node),
            },
            "composite_literal" => match node.child_by_field_name("type") {
                Some(written) => match self.type_of(written) {
                    Type::Mux => Source::Mux,
                    Type::Local(local) => Source::Composite(local),
                    _ => Source::Other,
                },
                None => Source::Other,
            },
            "unary_expression" => match node.child_by_field_name("operand") {
                Some(operand) if operand.kind() == "composite_literal" => self.leaf(operand),
                _ => Source::Unknown,
            },
            "func_literal"
            | "int_literal"
            | "interpreted_string_literal"
            | "raw_string_literal" => Source::Other,
            _ => Source::Unknown,
        }
    }

    /// What `new(T)` or a call of a function of this file gives.
    fn given_by(&self, call: Node<'t>) -> Source<'c> {
        let Some(function) = call
            .child_by_field_name("function")
            .filter(|function| function.kind() == "identifier")
        else {
            return Source::Unknown;
        };
        let name = text(function, self.content);
        if self.lookup(name).is_some() {
            return Source::Unknown;
        }
        let given = match self.results.get(name) {
            Some(given) => *given,
            None if name == "new" => match call_arguments(call)[..] {
                [written] => self.type_of(written),
                _ => return Source::Unknown,
            },
            None => return Source::Unknown,
        };
        match given {
            Type::Local(local) => Source::Composite(local),
            _ => Source::Field(given),
        }
    }

    fn call(&mut self, call: Node<'t>) {
        let content = self.content;
        let Some(function) = call.child_by_field_name("function") else {
            return;
        };
        if function.kind() == "identifier" {
            let name = text(function, content);
            if self.taking.contains(name) && self.lookup(name).is_none() {
                self.callees.insert(function.id());
                let mut spread = false;
                let given = call_arguments(call)
                    .into_iter()
                    .map(|argument| {
                        spread |= argument.kind() == "variadic_argument";
                        (!spread).then(|| self.source(argument).0)
                    })
                    .collect();
                self.calls.entry(name).or_default().push(given);
            }
            return;
        }
        let Some((operand, field)) = method_call(call, content) else {
            return;
        };
        if operand.kind() == "call_expression" {
            self.called_on.insert(operand.id());
        }
        if !GIN_METHODS.contains(&field) && !matches!(field, "Handle" | "HandleFunc" | "Match") {
            return;
        }
        let arguments = call_arguments(call);
        let Some(&last) = arguments.last() else {
            return;
        };
        if arguments.len() < 2 || call.has_error() {
            return;
        }
        let (object, written) = self.source(operand);
        let gin_handler = self.gin_handler(last);
        let http_handler = self.http_handler(last);
        self.candidates.push(Candidate {
            object,
            written: text(written, content),
            plain: matches!(operand.kind(), "identifier" | "selector_expression"),
            call: call.id(),
            field,
            arguments,
            gin_handler,
            http_handler,
        });
    }

    /// The name of a handler that is a function written as such.
    fn named(&self, node: Node<'t>) -> &'c str {
        match node.kind() {
            "identifier" => text(node, self.content),
            "selector_expression" => node
                .child_by_field_name("field")
                .map_or(UNKNOWN, |field| text(field, self.content)),
            "func_literal" => "<func_literal>",
            _ => UNKNOWN,
        }
    }

    /// The function of the conversion `http.HandlerFunc(f)`.
    fn converted(&self, call: Node<'t>) -> Option<Node<'t>> {
        let (operand, field) = method_call(call, self.content)?;
        if field != "HandlerFunc" || !self.is_package(operand, self.http.as_deref()) {
            return None;
        }
        match call_arguments(call)[..] {
            [only] => Some(only),
            _ => None,
        }
    }

    /// A call gives a Gin handler and is none, except `gin.WrapF(f)`.
    fn gin_handler(&self, node: Node<'t>) -> &'c str {
        if node.kind() != "call_expression" {
            return self.named(node);
        }
        match method_call(node, self.content) {
            Some((operand, "WrapF")) if self.is_package(operand, self.gin.as_deref()) => {
                match call_arguments(node)[..] {
                    [only] => self.named(self.converted(only).unwrap_or(only)),
                    _ => UNKNOWN,
                }
            }
            _ => UNKNOWN,
        }
    }

    /// Through the calls around it, the one function that is given as a handler.
    fn http_handler(&self, node: Node<'t>) -> &'c str {
        if node.kind() != "call_expression" {
            return self.named(node);
        }
        if let Some(function) = self.converted(node) {
            return self.named(function);
        }
        let mut found = Vec::new();
        let mut open = call_arguments(node);
        while let Some(argument) = open.pop() {
            match argument.kind() {
                "call_expression" => match self.converted(argument) {
                    Some(function) => found.push(self.named(function)),
                    None => open.extend(call_arguments(argument)),
                },
                "identifier" => {
                    let name = text(argument, self.content);
                    if self.handlers.contains(name) && self.lookup(name).is_none() {
                        found.push(name);
                    }
                }
                _ => {}
            }
        }
        match found[..] {
            [only] => only,
            _ => UNKNOWN,
        }
    }

    fn by_name(&self, name: &str) -> Kind {
        if self.gin.is_some() && !self.other_router && DEFAULT_NAMES.contains(&name) {
            Kind::Default
        } else {
            Kind::Unknown
        }
    }

    fn kind(&self, source: usize, memo: &mut Memo, depth: usize) -> Kind {
        match self.sources[source] {
            Source::Engine => Kind::Gin,
            Source::Mux => Kind::Mux,
            Source::Other | Source::Composite(_) => Kind::Other,
            Source::Unknown | Source::Param { .. } => Kind::Unknown,
            Source::Free(name) => self.by_name(name),
            Source::Name(binding) => self.binding_kind(binding, memo, depth),
            Source::Field(Type::Engine | Type::Group) => Kind::Gin,
            Source::Field(Type::Mux) => Kind::Mux,
            Source::Field(_) => Kind::Other,
            Source::Group { base, .. } => match self.kind(base, memo, depth) {
                Kind::Gin | Kind::Default => Kind::Gin,
                Kind::Other | Kind::Mux => Kind::Other,
                Kind::Unknown => Kind::Unknown,
            },
        }
    }

    fn binding_kind(&self, id: usize, memo: &mut Memo, depth: usize) -> Kind {
        let binding = &self.bindings[id];
        match binding.declared {
            Some(Type::Engine | Type::Group) => return Kind::Gin,
            Some(Type::Mux) => return Kind::Mux,
            Some(_) => return Kind::Other,
            None => {}
        }
        if let Some(kind) = memo.kinds[id] {
            return kind;
        }
        if depth > MAX_CHAIN {
            return Kind::Unknown;
        }
        // Stands while the values are read, so a circle adds nothing.
        memo.kinds[id] = Some(Kind::Unknown);
        let (mut gin, mut mux, mut other) = (false, false, false);
        for &value in &binding.values {
            match self.kind(value, memo, depth + 1) {
                Kind::Gin => gin = true,
                Kind::Mux => mux = true,
                Kind::Other => other = true,
                Kind::Unknown | Kind::Default => {}
            }
        }
        let kind = match (gin, mux, other) {
            (_, _, true) | (true, true, false) => Kind::Other,
            (true, false, false) => Kind::Gin,
            (false, true, false) => Kind::Mux,
            (false, false, false) => self.by_name(binding.name),
        };
        memo.kinds[id] = Some(kind);
        kind
    }

    /// The whole prefix that this file gives an object: empty for an engine,
    /// `None` when it cannot be told.
    fn prefix(&self, source: usize, memo: &mut Memo, depth: usize) -> Option<String> {
        if depth > MAX_CHAIN {
            return None;
        }
        match self.sources[source] {
            Source::Engine | Source::Field(Type::Engine) => Some(String::new()),
            Source::Group { base, path } => {
                let base = self.prefix(base, memo, depth + 1)?;
                Some(join_group(&base, path?))
            }
            Source::Name(id) => {
                let binding = &self.bindings[id];
                if binding.declared == Some(Type::Engine) {
                    return Some(String::new());
                }
                if let Some(known) = &memo.prefixes[id] {
                    return known.clone();
                }
                // Stands while the values are read, so a circle has none.
                memo.prefixes[id] = Some(None);
                let prefix = self.same_prefix(binding.values.iter().copied(), memo, depth);
                memo.prefixes[id] = Some(prefix.clone());
                prefix
            }
            Source::Param { function, index } => {
                if self.passed_on.contains(function) {
                    return None;
                }
                let calls = self.calls.get(function)?;
                let given: Option<Vec<usize>> = calls
                    .iter()
                    .map(|call| call.get(index).copied().flatten())
                    .collect();
                self.same_prefix(given?.into_iter(), memo, depth)
            }
            _ => None,
        }
    }

    fn same_prefix(
        &self,
        sources: impl Iterator<Item = usize>,
        memo: &mut Memo,
        depth: usize,
    ) -> Option<String> {
        let mut same: Option<String> = None;
        for source in sources {
            let prefix = self.prefix(source, memo, depth + 1)?;
            if same.as_ref().is_some_and(|other| *other != prefix) {
                return None;
            }
            same = Some(prefix);
        }
        same
    }

    fn rows(&self) -> Vec<ExtractedRoute> {
        let mut memo = Memo {
            kinds: vec![None; self.bindings.len()],
            prefixes: vec![None; self.bindings.len()],
        };
        let mut routes = Vec::new();
        for candidate in &self.candidates {
            let kind = self.kind(candidate.object, &mut memo, 0);
            if matches!(kind, Kind::Gin | Kind::Default) {
                self.gin_rows(candidate, &mut memo, &mut routes);
            }
            if matches!(candidate.field, "Handle" | "HandleFunc") {
                self.nethttp_row(candidate, kind, &mut routes);
            }
        }
        routes
    }

    fn after(&self, arguments: &[Node<'t>], from: usize) -> Vec<String> {
        arguments
            .iter()
            .skip(from)
            .map(|argument| node_text(*argument, self.content))
            .collect()
    }

    fn gin_rows(
        &self,
        candidate: &Candidate<'c, 't>,
        memo: &mut Memo,
        routes: &mut Vec<ExtractedRoute>,
    ) {
        let arguments = &candidate.arguments;
        let (field, written, handler) = (candidate.field, candidate.written, candidate.gin_handler);
        // The methods, the place of the path, and what evidence shows before it.
        let (methods, at, before) = match field {
            "Handle" => match literal(arguments[0], self.content) {
                Some(method) if is_method_name(method) => {
                    (vec![method], 1, format!("\"{method}\", "))
                }
                _ => return,
            },
            "Match" => match listed_methods(arguments[0], self.content) {
                Some(methods) => (methods, 1, String::new()),
                None => return,
            },
            "Any" => (vec!["ANY"], 0, String::new()),
            "HandleFunc" => return,
            _ => (vec![field], 0, String::new()),
        };
        // A handler has to follow the path.
        if arguments.len() < at + 2 {
            return;
        }
        let Some(path) = literal(arguments[at], self.content) else {
            return;
        };
        let prefix = self.prefix(candidate.object, memo, 0);
        // On the engine itself `""` and `x` are the routes `/` and `/x`.
        let slash = prefix.as_deref() == Some("") && !path.starts_with('/');
        let stored = format!("{}{path}", if slash { "/" } else { "" });
        let prefix = prefix.filter(|prefix| !prefix.is_empty());
        for method in methods {
            routes.push(row(
                method.to_string(),
                stored.clone(),
                "gin",
                handler,
                prefix.clone(),
                format!("{written}.{field}({before}\"{path}\", {handler})"),
                self.after(arguments, at + 1),
            ));
        }
    }

    fn nethttp_row(
        &self,
        candidate: &Candidate<'c, 't>,
        kind: Kind,
        routes: &mut Vec<ExtractedRoute>,
    ) {
        let [pattern, _] = candidate.arguments[..] else {
            return;
        };
        let Some(pattern) = literal(pattern, self.content).filter(|p| !p.is_empty()) else {
            return;
        };
        let read = match kind {
            Kind::Mux => true,
            Kind::Unknown | Kind::Default => {
                self.http.is_some()
                    && !self.other_router
                    && candidate.plain
                    && pattern.contains('/')
                    && !self.called_on.contains(&candidate.call)
            }
            Kind::Gin | Kind::Other => false,
        };
        if !read {
            return;
        }
        let (method, path) = parse_nethttp_pattern(pattern);
        let handler = candidate.http_handler;
        let (written, field) = (candidate.written, candidate.field);
        routes.push(row(
            method,
            path,
            "nethttp",
            handler,
            None,
            format!("{written}.{field}(\"{pattern}\", {handler})"),
            self.after(&candidate.arguments, 1),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `METHOD path handler framework`, then ` @prefix` when there is one.
    fn rows(content: &str) -> Vec<String> {
        let mut rows: Vec<String> = extract_routes(content, &[])
            .unwrap()
            .into_iter()
            .map(|r| {
                let prefix = r.mount_prefix.map(|p| format!(" @{p}")).unwrap_or_default();
                format!(
                    "{} {} {} {}{prefix}",
                    r.method, r.path_pattern, r.handler_name, r.framework
                )
            })
            .collect();
        rows.sort();
        rows
    }

    fn sorted(expected: &[&str]) -> Vec<String> {
        let mut expected: Vec<String> = expected.iter().map(|row| row.to_string()).collect();
        expected.sort();
        expected
    }

    #[test]
    fn each_listed_gin_form_gives_its_rows() {
        let content = r#"
package main

import "github.com/gin-gonic/gin"

func main() {
    r := gin.Default()
    r.GET("/plain", list)
    r.POST("/middleware", auth, pay)
    r.PUT(`/raw`, api.Show)
    r.DELETE("/written", func(c *gin.Context) {})
    r.PATCH("/spread", handlers...)
    r.HEAD("/made", NewHandler(db))
    r.OPTIONS("/wrapped", gin.WrapF(health))
    r.Any("/any", list)
    r.Handle("GET", "/handle", list)
    r.Match([]string{"GET", "POST"}, "/match", list)
    r.GET("/chain", list).POST("/chain", pay)
    v1 := r.Group("/v1")
    v1.GET("/group", list)
    v1.GET("", root)
    {
        v2 := v1.Group("v2/", auth)
        v2.GET("/in-group", list)
    }
    r.Group("/on").GET("/call", list)
    safe := r.Group("/safe").Use(auth)
    safe.GET("/used", list)
    register(r.Group("/reg"))
}

func register(rg *gin.RouterGroup) {
    rg.POST("/param", pay)
}
"#;
        assert_eq!(
            rows(content),
            sorted(&[
                "GET /plain list gin",
                "POST /middleware pay gin",
                "PUT /raw Show gin",
                "DELETE /written <func_literal> gin",
                "PATCH /spread <unknown> gin",
                "HEAD /made <unknown> gin",
                "OPTIONS /wrapped health gin",
                "ANY /any list gin",
                "GET /handle list gin",
                "GET /match list gin",
                "POST /match list gin",
                "GET /chain list gin",
                "POST /chain pay gin",
                "GET /group list gin @/v1",
                "GET  root gin @/v1",
                "GET /in-group list gin @/v1/v2/",
                "GET /call list gin @/on",
                "GET /used list gin @/safe",
                "POST /param pay gin @/reg",
            ])
        );
    }

    #[test]
    fn nethttp_forms_and_handlers_in_calls() {
        let content = r#"
package main

import "net/http"

var shared = http.NewServeMux()

type Server struct{ mux *http.ServeMux }

func home(w http.ResponseWriter, r *http.Request) {}

func (s *Server) routes(extra *http.ServeMux, other http.ServeMux) {
    s.mux.HandleFunc("/field", s.show)
    extra.Handle("/param", files)
    other.HandleFunc("/value", home)
    shared.HandleFunc("GET /shared/{id}", home)
    http.DefaultServeMux.HandleFunc("/default", home)
    http.Handle("/convert", http.HandlerFunc(home))
    http.Handle("/around", limit(http.HandlerFunc(s.show)))
    http.Handle("/deep", logged(limit(home, 3), "x"))
    http.Handle("/built", promhttp.Handler())
    http.Handle("/two", choose(home, http.HandlerFunc(other)))
    unknown.HandleFunc("/unknown", home)
}
"#;
        assert_eq!(
            rows(content),
            sorted(&[
                "ANY /field show nethttp",
                "ANY /param files nethttp",
                "ANY /value home nethttp",
                "GET /shared/{id} home nethttp",
                "ANY /default home nethttp",
                "ANY /convert home nethttp",
                "ANY /around show nethttp",
                "ANY /deep home nethttp",
                "ANY /built <unknown> nethttp",
                "ANY /two <unknown> nethttp",
                "ANY /unknown home nethttp",
            ])
        );
    }

    #[test]
    fn forms_that_give_no_row() {
        let gin = r#"
package main

import (
    "net/http"

    "github.com/gin-gonic/gin"
)

type Bus struct{}

func main(events *Bus) {
    r := gin.Default()
    r.GET("/only-path")
    r.Get("/case", h)
    r.GET(path, h)
    r.GET("/esc\n", h)
    r.GET(base+"/x", h)
    r.Handle(method, "/x", h)
    r.Handle("get", "/x", h)
    r.Match(methods, "/x", h)
    r.Static("/files", "./public")
    events.Handle("a/b", h)
    local := &Bus{}
    local.HandleFunc("/x", h)
    bus.Handle("created", h)
    made().HandleFunc("/x", h)
    other.HandleFunc("/x", h).Methods("GET")
    http.HandleFunc(pattern, h)
}
"#;
        assert_eq!(rows(gin), Vec::<String>::new());

        let other_router = r#"
package main

import (
    "net/http"

    "github.com/gorilla/mux"
)

func main() {
    r := mux.NewRouter()
    r.HandleFunc("/x", h)
    s.HandleFunc("/y", h)
}
"#;
        assert_eq!(rows(other_router), Vec::<String>::new());
    }

    #[test]
    fn what_a_call_of_this_file_gives_is_its_type() {
        let content = r#"
package main

import (
    "net/http"

    "github.com/gin-gonic/gin"
)

type Client struct{ mux *http.ServeMux }

func NewClient() *Client { return nil }
func open() (*Client, error) { return nil, nil }
func newMux() *http.ServeMux { return nil }
func newEngine() *gin.Engine { return nil }

func main() {
    a := new(Client)
    a.Handle("/no", h)
    b := NewClient()
    b.Handle("/no", h)
    b.mux.HandleFunc("/field", h)
    r, err := open()
    r.GET("/no", h)
    m := new(http.ServeMux)
    m.Handle("/new", h)
    n := newMux()
    n.HandleFunc("PROPFIND /dav/{p}", h)
    e := newEngine()
    e.GET("", h)
    e.GET("bare", h)
    e.Group("").GET("", h)
    v1 := e.Group("/v1")
    v1.GET("bare", h)
    register(e.Group("/reg"))
    s.register()
}

func (s *Server) register() {}

func register(rg *gin.RouterGroup) { rg.GET("/x", h) }
"#;
        assert_eq!(
            rows(content),
            sorted(&[
                "ANY /field h nethttp",
                "ANY /new h nethttp",
                "PROPFIND /dav/{p} h nethttp",
                "GET / h gin",
                "GET / h gin",
                "GET /bare h gin",
                "GET bare h gin @/v1",
                "GET /x h gin @/reg",
            ])
        );
    }

    #[test]
    fn objects_and_scopes() {
        let content = r#"
package main

import web "github.com/gin-gonic/gin"

var global = web.New()

type API struct {
    router web.IRouter
    engine *web.Engine
}

func (a *API) routes(e *web.Engine, i web.IRoutes) {
    a.router.GET("/field", h)
    a.engine.GET("/engine-field", h)
    e.GET("/param", h)
    i.GET("/iroutes", h)
    global.GET("/global", h)
    a.missing.GET("/no", h)
}

func blocks() {
    v := web.Default().Group("/outer")
    {
        v := v.Group("/inner")
        v.GET("/inside", h)
    }
    v.GET("/after", h)
}

func names(g *Group) {
    g.GET("/no", h)
    router := newRouter()
    router.GET("/made", h)
    engine := &Car{}
    engine.GET("/no", h)
    r.GET("/default", h)
}
"#;
        assert_eq!(
            rows(content),
            sorted(&[
                "GET /field h gin",
                "GET /engine-field h gin",
                "GET /param h gin",
                "GET /iroutes h gin",
                "GET /global h gin",
                "GET /inside h gin @/outer/inner",
                "GET /after h gin @/outer",
                // A call of this package does not say what `router` is.
                "GET /made h gin",
                "GET /default h gin",
            ])
        );
        let without = r#"
package main

func main() {
    r.GET("/x", h)
    router.POST("/y", h)
}
"#;
        assert_eq!(rows(without), Vec::<String>::new());
    }

    #[test]
    fn a_prefix_that_cannot_be_told_is_none() {
        let content = r#"
package main

import "github.com/gin-gonic/gin"

func main() {
    r := gin.Default()
    built := r.Group(base)
    built.GET("/built", h)
    twice := r.Group("/a")
    twice = r.Group("/b")
    twice.GET("/twice", h)
    same := r.Group("/s")
    same = r.Group("/s")
    same.GET("/same", h)
    circle := r.Group("/c")
    circle = circle.Group("/d")
    circle.GET("/circle", h)
    differ(r.Group("/one"))
    differ(r.Group("/two"))
    value(r.Group("/v"))
    each(value)
}

func differ(rg *gin.RouterGroup) { rg.GET("/differ", h) }
func value(rg *gin.RouterGroup)  { rg.GET("/value", h) }
func uncalled(rg gin.IRouter)    { rg.GET("/uncalled", h) }
"#;
        assert_eq!(
            rows(content),
            sorted(&[
                "GET /built h gin",
                "GET /twice h gin",
                "GET /same h gin @/s",
                "GET /circle h gin",
                "GET /differ h gin",
                "GET /value h gin",
                "GET /uncalled h gin",
            ])
        );
    }

    #[test]
    fn parse_nethttp_pattern_method_and_path() {
        assert_eq!(
            parse_nethttp_pattern("GET /items/{id}"),
            ("GET".to_string(), "/items/{id}".to_string())
        );
        assert_eq!(
            parse_nethttp_pattern("POST /users"),
            ("POST".to_string(), "/users".to_string())
        );
        assert_eq!(
            parse_nethttp_pattern("/health"),
            ("ANY".to_string(), "/health".to_string())
        );
        assert_eq!(
            parse_nethttp_pattern("GET example.com/path"),
            ("GET".to_string(), "example.com/path".to_string())
        );
        assert_eq!(
            parse_nethttp_pattern("example.com/path"),
            ("ANY".to_string(), "example.com/path".to_string())
        );
    }

    #[test]
    fn extract_nethttp_handlefunc() {
        let content = r#"
package main

import "net/http"

func getItem(w http.ResponseWriter, r *http.Request) {}

func main() {
    mux := http.NewServeMux()
    mux.HandleFunc("GET /items/{id}", getItem)
    http.HandleFunc("/health", getItem)
}
"#;
        let routes = extract_routes(content, &[]).unwrap();
        let get_item = routes
            .iter()
            .find(|r| r.path_pattern == "/items/{id}" && r.framework == "nethttp")
            .expect("GET /items/{id}");
        assert_eq!(get_item.method, "GET");
        assert_eq!(get_item.handler_name, "getItem");
        assert_eq!(get_item.route_source, "METHOD_CALL");
        assert!(get_item.is_dynamic);

        let health = routes
            .iter()
            .find(|r| r.path_pattern == "/health" && r.framework == "nethttp")
            .expect("/health");
        // Methodless HandleFunc matches all methods → ANY, not GET.
        assert_eq!(health.method, "ANY");
    }

    #[test]
    fn extract_gin_routes() {
        let content = r#"
package main

import "github.com/gin-gonic/gin"

func listUsers(c *gin.Context) {}
func createUser(c *gin.Context) {}

func main() {
    r := gin.Default()
    r.GET("/users", listUsers)
    r.POST("/users", createUser)
}
"#;
        let routes = extract_routes(content, &[]).unwrap();
        let get = routes
            .iter()
            .find(|r| r.path_pattern == "/users" && r.method == "GET" && r.framework == "gin")
            .expect("gin GET /users");
        assert_eq!(get.handler_name, "listUsers");
        assert_eq!(get.route_source, "METHOD_CALL");

        let post = routes
            .iter()
            .find(|r| r.path_pattern == "/users" && r.method == "POST" && r.framework == "gin")
            .expect("gin POST /users");
        assert_eq!(post.handler_name, "createUser");
    }

    #[test]
    fn extract_gin_routes_from_var_declaration() {
        let content = r#"
package main

import "github.com/gin-gonic/gin"

func listUsers(c *gin.Context) {}

func main() {
    var api = gin.Default()
    api.GET("/items", listUsers)
}
"#;
        let routes = extract_routes(content, &[]).unwrap();
        let get = routes
            .iter()
            .find(|r| r.path_pattern == "/items" && r.method == "GET" && r.framework == "gin")
            .expect("gin GET /items via var api = gin.Default()");
        assert_eq!(get.handler_name, "listUsers");
    }
}
