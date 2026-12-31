//! Flask and FastAPI routes, read from the syntax tree (0882). A row can be
//! missing for a form that `docs/Features.md` does not list, but it is never
//! wrong, so whatever cannot be told gives no row or no prefix.

use crate::index::routes::ExtractedRoute;
use crate::index::symbols::Symbol;
use miette::{IntoDiagnostic, Result};
use std::collections::HashMap;
use tree_sitter::{Node, Parser};

/// Names that count although the file does not say what they are.
const DEFAULT_NAMES: &[&str] = &["app", "router", "api_router", "bp", "blueprint"];
const FLASK_CALLS: &[&str] = &["route", "get", "post", "put", "delete", "patch"];
const FASTAPI_CALLS: &[&str] = &[
    "get",
    "post",
    "put",
    "delete",
    "patch",
    "head",
    "options",
    "trace",
    "api_route",
];
/// A longer chain of routers gets no prefix.
const MAX_ROUTER_CHAIN: usize = 32;

pub fn extract_routes(content: &str, _symbols: &[Symbol]) -> Result<Vec<ExtractedRoute>> {
    let mut parser = Parser::new();
    let language = tree_sitter_python::LANGUAGE;
    parser.set_language(&language.into()).into_diagnostic()?;

    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;

    // What an object is and where it is mounted can be said below its routes,
    // so the whole file is noted before the first row.
    let mut facts = Facts::default();
    let mut decorated = Vec::new();
    let mut cursor = tree.walk();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        facts.note(node, content);
        if node.kind() == "decorated_definition" {
            decorated.push(node);
        }
        stack.extend(node.named_children(&mut cursor));
    }
    decorated.sort_by_key(|node| node.start_byte());
    facts.note_loose_registrations();

    let mut prefixes = HashMap::new();
    let mut routes = Vec::new();
    for definition in decorated {
        facts.rows(definition, content, &mut prefixes, &mut routes);
    }
    Ok(routes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framework {
    Flask,
    FastApi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Flask,
    Blueprint,
    FastApi,
    Router,
}

impl Kind {
    /// What a constructor or a type of this name makes.
    fn of(name: &str) -> Option<Self> {
        match name {
            "Flask" | "flask.Flask" => Some(Self::Flask),
            "Blueprint" | "flask.Blueprint" => Some(Self::Blueprint),
            "FastAPI" | "fastapi.FastAPI" => Some(Self::FastApi),
            "APIRouter" | "fastapi.APIRouter" => Some(Self::Router),
            _ => None,
        }
    }

    fn framework(self) -> Framework {
        match self {
            Self::Flask | Self::Blueprint => Framework::Flask,
            Self::FastApi | Self::Router => Framework::FastApi,
        }
    }
}

/// A prefix argument as the call writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Given {
    Absent,
    Literal(String),
    /// No string literal, so its value cannot be told.
    Unknown,
}

/// One place that says what a name is.
struct Making {
    kind: Kind,
    prefix: Given,
    from: usize,
    /// The end of the function for a parameter, else `usize::MAX`.
    until: usize,
}

/// A `register_blueprint` or `include_router` of a name.
struct Registration<'c> {
    /// `None` when it is registered on something other than a plain name.
    parent: Option<&'c str>,
    blueprint: bool,
    prefix: Given,
}

#[derive(Default)]
struct Object<'c> {
    makings: Vec<Making>,
    /// The name is also bound to something that says no prefix.
    rebound: bool,
    registered: Vec<Registration<'c>>,
}

/// The arguments of one call.
#[derive(Default)]
struct Arguments<'t, 'c> {
    first: Option<Node<'t>>,
    keywords: Vec<(&'c str, Node<'t>)>,
    /// `*args` or `**kwargs`, which can hold any argument.
    splat: bool,
}

impl<'t, 'c> Arguments<'t, 'c> {
    fn of(call: Node<'t>, content: &'c str) -> Option<Self> {
        let list = call
            .child_by_field_name("arguments")
            .filter(|list| list.kind() == "argument_list")?;
        let mut arguments = Self::default();
        let mut cursor = list.walk();
        for child in list.named_children(&mut cursor) {
            match child.kind() {
                "comment" => {}
                "list_splat" | "dictionary_splat" => arguments.splat = true,
                "keyword_argument" => {
                    if let (Some(name), Some(value)) = (
                        child.child_by_field_name("name"),
                        child.child_by_field_name("value"),
                    ) {
                        arguments.keywords.push((text(name, content), value));
                    }
                }
                _ => {
                    arguments.first.get_or_insert(child);
                }
            }
        }
        Some(arguments)
    }

    fn keyword(&self, name: &str) -> Option<Node<'t>> {
        self.keywords
            .iter()
            .find(|(keyword, _)| *keyword == name)
            .map(|(_, value)| *value)
    }

    fn prefix(&self, name: &str, content: &str) -> Given {
        if self.splat {
            return Given::Unknown;
        }
        match self.keyword(name) {
            None => Given::Absent,
            Some(value) if value.kind() == "none" => Given::Absent,
            Some(value) => match literal(value, content) {
                Some(prefix) => Given::Literal(prefix.to_string()),
                None => Given::Unknown,
            },
        }
    }
}

fn text<'c>(node: Node, content: &'c str) -> &'c str {
    content.get(node.byte_range()).unwrap_or("")
}

/// The value of a string literal that can be read as written.
fn literal<'c>(node: Node, content: &'c str) -> Option<&'c str> {
    if node.kind() != "string" || node.has_error() {
        return None;
    }
    let mut start = None;
    let mut end = None;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "string_start" => start = Some(child),
            "string_end" => end = Some(child),
            "interpolation" => return None,
            _ => {}
        }
    }
    let (start, end) = (start?, end?);
    let opening = text(start, content);
    let letters = &opening[..opening.find(['"', '\''])?];
    let raw = matches!(letters, "r" | "R");
    if !raw && !matches!(letters, "" | "u" | "U") {
        return None;
    }
    let value = content.get(start.end_byte()..end.start_byte())?;
    (raw || !value.contains('\\')).then_some(value)
}

/// The methods of a `route` or `api_route` call, `None` when they cannot be told.
fn listed_methods(arguments: &Arguments, content: &str) -> Option<Vec<String>> {
    let Some(value) = arguments.keyword("methods") else {
        return Some(vec!["GET".to_string()]);
    };
    if !matches!(value.kind(), "list" | "tuple" | "set") {
        return None;
    }
    let mut methods: Vec<String> = Vec::new();
    let mut cursor = value.walk();
    for child in value.named_children(&mut cursor) {
        if child.kind() == "comment" {
            continue;
        }
        let method = literal(child, content)?.to_ascii_uppercase();
        if !methods.contains(&method) {
            methods.push(method);
        }
    }
    Some(methods)
}

#[derive(Default)]
struct Facts<'c> {
    objects: HashMap<&'c str, Object<'c>>,
    imports_flask: bool,
    imports_fastapi: bool,
    /// A loop variable or the like is registered, which can be any blueprint
    /// (or router) of the file.
    loose_blueprint: bool,
    loose_router: bool,
}

impl<'c> Facts<'c> {
    fn note(&mut self, node: Node, content: &'c str) {
        match node.kind() {
            "import_statement" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    let module = child.child_by_field_name("name").unwrap_or(child);
                    self.import(text(module, content));
                }
            }
            "import_from_statement" => {
                if let Some(module) = node.child_by_field_name("module_name") {
                    self.import(text(module, content));
                }
            }
            "assignment" => self.assignment(node, content),
            "for_statement" | "for_in_clause" => {
                if let Some(left) = node.child_by_field_name("left") {
                    self.rebind(left, content);
                }
            }
            "function_definition" => self.parameters(node, content),
            "call" => self.registration(node, content),
            _ => {}
        }
    }

    fn import(&mut self, module: &str) {
        match module.split('.').next() {
            Some("flask") => self.imports_flask = true,
            Some("fastapi") => self.imports_fastapi = true,
            _ => {}
        }
    }

    fn object(&mut self, name: &'c str) -> &mut Object<'c> {
        self.objects.entry(name).or_default()
    }

    /// Every name that the target `left` binds.
    fn rebind(&mut self, left: Node, content: &'c str) {
        let mut targets = vec![left];
        let mut cursor = left.walk();
        while let Some(target) = targets.pop() {
            match target.kind() {
                "identifier" => self.object(text(target, content)).rebound = true,
                "pattern_list" | "tuple_pattern" | "list_pattern" | "list_splat_pattern" => {
                    targets.extend(target.named_children(&mut cursor));
                }
                // `a.b = ..` and `a[b] = ..` bind no name.
                _ => {}
            }
        }
    }

    fn assignment(&mut self, node: Node, content: &'c str) {
        let (Some(left), Some(mut value)) = (
            node.child_by_field_name("left"),
            node.child_by_field_name("right"),
        ) else {
            return;
        };
        // `a = b = Flask(..)`.
        while value.kind() == "assignment" {
            match value.child_by_field_name("right") {
                Some(right) => value = right,
                None => break,
            }
        }
        // `app = None` comes before the real value.
        if value.kind() == "none" {
            return;
        }
        let made = value
            .child_by_field_name("function")
            .filter(|_| value.kind() == "call")
            .and_then(|function| Kind::of(text(function, content)));
        let Some(kind) = made.filter(|_| left.kind() == "identifier") else {
            self.rebind(left, content);
            return;
        };
        let keyword = match kind {
            Kind::Blueprint => Some("url_prefix"),
            Kind::Router => Some("prefix"),
            Kind::Flask | Kind::FastApi => None,
        };
        let prefix = match keyword {
            Some(keyword) => Arguments::of(value, content).map_or(Given::Unknown, |arguments| {
                arguments.prefix(keyword, content)
            }),
            None => Given::Absent,
        };
        self.object(text(left, content)).makings.push(Making {
            kind,
            prefix,
            from: node.start_byte(),
            until: usize::MAX,
        });
    }

    fn parameters(&mut self, function: Node, content: &'c str) {
        let Some(parameters) = function.child_by_field_name("parameters") else {
            return;
        };
        let mut cursor = parameters.walk();
        for parameter in parameters.named_children(&mut cursor) {
            let name = match parameter.kind() {
                "identifier" => Some(parameter),
                "default_parameter" | "typed_default_parameter" => {
                    parameter.child_by_field_name("name")
                }
                "typed_parameter" => parameter.named_child(0),
                _ => None,
            };
            let Some(name) = name.filter(|name| name.kind() == "identifier") else {
                continue;
            };
            let kind = parameter
                .child_by_field_name("type")
                .and_then(|annotation| Kind::of(text(annotation, content)));
            let object = self.object(text(name, content));
            object.rebound = true;
            if let Some(kind) = kind {
                object.makings.push(Making {
                    kind,
                    prefix: Given::Unknown,
                    from: function.start_byte(),
                    until: function.end_byte(),
                });
            }
        }
    }

    fn registration(&mut self, call: Node, content: &'c str) {
        let Some(function) = call
            .child_by_field_name("function")
            .filter(|function| function.kind() == "attribute")
        else {
            return;
        };
        let (Some(object), Some(method)) = (
            function.child_by_field_name("object"),
            function.child_by_field_name("attribute"),
        ) else {
            return;
        };
        let (blueprint, child_keyword, prefix_keyword) = match text(method, content) {
            "register_blueprint" => (true, "blueprint", "url_prefix"),
            "include_router" => (false, "router", "prefix"),
            _ => return,
        };
        let Some(arguments) = Arguments::of(call, content) else {
            return;
        };
        let Some(child) = arguments
            .first
            .or_else(|| arguments.keyword(child_keyword))
            .filter(|child| child.kind() == "identifier")
        else {
            return;
        };
        let registration = Registration {
            parent: (object.kind() == "identifier").then(|| text(object, content)),
            blueprint,
            prefix: arguments.prefix(prefix_keyword, content),
        };
        self.object(text(child, content))
            .registered
            .push(registration);
    }

    fn note_loose_registrations(&mut self) {
        for object in self.objects.values().filter(|object| object.rebound) {
            for registration in &object.registered {
                if registration.blueprint {
                    self.loose_blueprint = true;
                } else {
                    self.loose_router = true;
                }
            }
        }
    }

    /// The framework of the object `name` for the decorator at byte `at`.
    fn framework(&self, name: &str, call: &str, at: usize) -> Option<Framework> {
        let makings: Vec<&Making> = self
            .objects
            .get(name)
            .map(|object| {
                object
                    .makings
                    .iter()
                    .filter(|m| m.until == usize::MAX || (m.from..m.until).contains(&at))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(first) = makings.first() {
            let framework = first.kind.framework();
            if makings.iter().all(|m| m.kind.framework() == framework) {
                return Some(framework);
            }
            return makings
                .iter()
                .filter(|m| m.from < at)
                .max_by_key(|m| m.from)
                .map(|m| m.kind.framework());
        }
        if !DEFAULT_NAMES.contains(&name) {
            return None;
        }
        Some(match (self.imports_flask, self.imports_fastapi) {
            (true, false) => Framework::Flask,
            (false, true) => Framework::FastApi,
            _ if call == "route" => Framework::Flask,
            _ => Framework::FastApi,
        })
    }

    /// The whole prefix that this file gives the blueprint or router `name`:
    /// empty when it has none, `None` when it cannot be told.
    fn prefix(
        &self,
        name: &'c str,
        wanted: Kind,
        known: &mut HashMap<&'c str, Option<String>>,
        depth: usize,
    ) -> Option<String> {
        if let Some(prefix) = known.get(name) {
            return prefix.clone();
        }
        if depth > MAX_ROUTER_CHAIN {
            return None;
        }
        // Stands while the parents are read, so a circle ends without a prefix.
        known.insert(name, None);
        let prefix = self.read_prefix(name, wanted, known, depth);
        known.insert(name, prefix.clone());
        prefix
    }

    fn read_prefix(
        &self,
        name: &str,
        wanted: Kind,
        known: &mut HashMap<&'c str, Option<String>>,
        depth: usize,
    ) -> Option<String> {
        let object = self.objects.get(name)?;
        let first = object.makings.first()?;
        let differs = |m: &Making| m.kind != wanted || m.prefix != first.prefix;
        if object.rebound || object.makings.iter().any(differs) {
            return None;
        }
        let own = match &first.prefix {
            Given::Absent => "",
            Given::Literal(prefix) => prefix,
            Given::Unknown => return None,
        };
        let blueprint = wanted == Kind::Blueprint;
        if (blueprint && self.loose_blueprint) || (!blueprint && self.loose_router) {
            return None;
        }
        let mut mounted: Option<String> = None;
        for registration in object
            .registered
            .iter()
            .filter(|registration| registration.blueprint == blueprint)
        {
            let parent_is = |kind: Kind| {
                registration
                    .parent
                    .and_then(|parent| self.objects.get(parent))
                    .is_some_and(|parent| parent.makings.iter().any(|m| m.kind == kind))
            };
            let here = if blueprint {
                // A blueprint in a blueprint also has the prefix of that one.
                if parent_is(Kind::Blueprint) {
                    return None;
                }
                match &registration.prefix {
                    Given::Absent => own.to_string(),
                    Given::Literal(prefix) => prefix.clone(),
                    Given::Unknown => return None,
                }
            } else {
                let parent = registration.parent?;
                let front = if parent_is(Kind::Router) {
                    self.prefix(parent, Kind::Router, known, depth + 1)?
                } else {
                    String::new()
                };
                match &registration.prefix {
                    Given::Absent => format!("{front}{own}"),
                    Given::Literal(prefix) => format!("{front}{prefix}{own}"),
                    Given::Unknown => return None,
                }
            };
            if mounted.as_ref().is_some_and(|other| *other != here) {
                return None;
            }
            mounted = Some(here);
        }
        Some(mounted.unwrap_or_else(|| own.to_string()))
    }

    /// The routes that the decorators of one definition register.
    fn rows(
        &self,
        definition: Node,
        content: &'c str,
        known: &mut HashMap<&'c str, Option<String>>,
        routes: &mut Vec<ExtractedRoute>,
    ) {
        let Some(function) = definition
            .child_by_field_name("definition")
            .filter(|function| function.kind() == "function_definition")
        else {
            return;
        };
        let Some(handler) = function.child_by_field_name("name") else {
            return;
        };
        let handler = text(handler, content);
        let mut cursor = definition.walk();
        let decorators: Vec<Node> = definition
            .named_children(&mut cursor)
            .filter(|child| child.kind() == "decorator")
            .collect();
        // Every decorator and the parameters of the function: what runs for the
        // route besides the body.
        let mut registered: Vec<String> = decorators
            .iter()
            .map(|decorator| text(*decorator, content).to_string())
            .collect();
        if let Some(parameters) = function.child_by_field_name("parameters") {
            registered.push(text(parameters, content).to_string());
        }

        for decorator in decorators {
            let mut cursor = decorator.walk();
            let Some(call) = decorator
                .named_children(&mut cursor)
                .find(|child| child.kind() != "comment")
                .filter(|call| call.kind() == "call" && !call.has_error())
            else {
                continue;
            };
            let Some(target) = call
                .child_by_field_name("function")
                .filter(|target| target.kind() == "attribute")
            else {
                continue;
            };
            let (Some(object), Some(method)) = (
                target
                    .child_by_field_name("object")
                    .filter(|object| object.kind() == "identifier"),
                target.child_by_field_name("attribute"),
            ) else {
                continue;
            };
            let (object, method) = (text(object, content), text(method, content));
            let Some(framework) = self.framework(object, method, decorator.start_byte()) else {
                continue;
            };
            let (calls, keyword, kind, label, open) = match framework {
                Framework::Flask => (FLASK_CALLS, "rule", Kind::Blueprint, "flask", '<'),
                Framework::FastApi => (FASTAPI_CALLS, "path", Kind::Router, "fastapi", '{'),
            };
            if !calls.contains(&method) {
                continue;
            }
            let Some(arguments) = Arguments::of(call, content).filter(|a| !a.splat) else {
                continue;
            };
            let Some(path) = arguments
                .first
                .or_else(|| arguments.keyword(keyword))
                .and_then(|path| literal(path, content))
            else {
                continue;
            };
            let methods = if matches!(method, "route" | "api_route") {
                listed_methods(&arguments, content)
            } else {
                Some(vec![method.to_ascii_uppercase()])
            };
            let Some(methods) = methods else {
                continue;
            };
            let mount_prefix = self
                .prefix(object, kind, known, 0)
                .filter(|prefix| !prefix.is_empty());
            let is_dynamic =
                path.contains(open) || mount_prefix.as_ref().is_some_and(|p| p.contains(open));
            for http_method in methods {
                routes.push(ExtractedRoute {
                    method: http_method,
                    path_pattern: path.to_string(),
                    handler_name: handler.to_string(),
                    framework: label.to_string(),
                    route_source: "DECORATOR".to_string(),
                    mount_prefix: mount_prefix.clone(),
                    is_dynamic,
                    route_confidence: 1.0,
                    evidence: format!("@{object}.{method}(\"{path}\") on {handler}"),
                    auth_requirements: None,
                    schema_refs: None,
                    owning_service: None,
                    consumers: None,
                    arguments: registered.clone(),
                    router_calls: Vec::new(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_routes_fastapi() {
        let content = r#"
from fastapi import APIRouter

router = APIRouter()

@router.get("/items/{item_id}")
def read_item(item_id: int):
    pass
"#;

        let routes = extract_routes(content, &[]).unwrap();
        let route = routes
            .iter()
            .find(|r| r.path_pattern == "/items/{item_id}" && r.framework == "fastapi")
            .expect("should find fastapi GET /items/{item_id} route");
        assert_eq!(route.method, "GET");
        assert_eq!(route.handler_name, "read_item");
        assert_eq!(route.route_source, "DECORATOR");
        assert!(route.is_dynamic);
        assert_eq!(route.route_confidence, 1.0);
    }

    #[test]
    fn test_extract_routes_flask_get() {
        let content = r#"
from flask import Flask

app = Flask(__name__)

@app.route("/users")
def get_users():
    return "users"
"#;

        let routes = extract_routes(content, &[]).unwrap();
        let route = routes
            .iter()
            .find(|r| r.path_pattern == "/users" && r.framework == "flask")
            .expect("should find flask GET /users route");
        assert_eq!(route.method, "GET");
        assert_eq!(route.handler_name, "get_users");
        assert_eq!(route.route_source, "DECORATOR");
        assert!(!route.is_dynamic);
        assert_eq!(route.route_confidence, 1.0);
    }

    #[test]
    fn test_extract_routes_flask_post() {
        let content = r#"
from flask import Flask

app = Flask(__name__)

@app.route("/items", methods=["POST"])
def create_item():
    return "created"
"#;

        let routes = extract_routes(content, &[]).unwrap();
        let route = routes
            .iter()
            .find(|r| r.path_pattern == "/items" && r.framework == "flask")
            .expect("should find flask POST /items route");
        assert_eq!(route.method, "POST");
        assert_eq!(route.handler_name, "create_item");
        assert_eq!(route.route_source, "DECORATOR");
        assert!(!route.is_dynamic);
        assert_eq!(route.route_confidence, 1.0);
    }

    /// `METHOD path handler framework`, then ` @prefix` when there is one.
    fn rows(content: &str) -> Vec<String> {
        extract_routes(content, &[])
            .unwrap()
            .into_iter()
            .map(|r| {
                let prefix = r.mount_prefix.map(|p| format!(" @{p}")).unwrap_or_default();
                format!(
                    "{} {} {} {}{prefix}",
                    r.method, r.path_pattern, r.handler_name, r.framework
                )
            })
            .collect()
    }

    #[test]
    fn each_listed_form_gives_its_rows() {
        let flask = r#"
import flask
app = flask.Flask(__name__)
pay = flask.Blueprint("pay", __name__)

@app.route('/single')
def a(): pass

@app.route(
    """/lines""",
    methods=["GET", "post"],  # comment
)
async def b(): pass

@app.route(rule=r"/raw\d", methods=("PUT",))
def c(): pass

@app.route("/set", methods={"DELETE"})
@login_required
def d(): pass

@pay.get("/get")
@pay.post("/post")
def e(): pass

@pay.put("/put")
@pay.delete("/delete")
@pay.patch("/b/<int:id>")
def f(): pass

class View:
    @app.route("/one")
    @app.route("/two")
    def g(self): pass
"#;
        assert_eq!(
            rows(flask),
            [
                "GET /single a flask",
                "GET /lines b flask",
                "POST /lines b flask",
                r"PUT /raw\d c flask",
                "DELETE /set d flask",
                "GET /get e flask",
                "POST /post e flask",
                "PUT /put f flask",
                "DELETE /delete f flask",
                "PATCH /b/<int:id> f flask",
                "GET /one g flask",
                "GET /two g flask",
            ]
        );

        let fastapi = r#"
from fastapi import FastAPI
import fastapi
api: FastAPI = FastAPI()
v2 = fastapi.APIRouter()

@api.get(path="/items/{id}")
async def a(): pass

@v2.post("/b", dependencies=[Depends(auth)])
@v2.put("/c")
@v2.delete("/d")
@v2.patch("/e")
@v2.head("/f")
@v2.options("/g")
@v2.trace("/h")
def b(): pass

@api.api_route("/i", methods=["GET", "HEAD"])
@api.api_route("/j")
def c(): pass
"#;
        assert_eq!(
            rows(fastapi),
            [
                "GET /items/{id} a fastapi",
                "POST /b b fastapi",
                "PUT /c b fastapi",
                "DELETE /d b fastapi",
                "PATCH /e b fastapi",
                "HEAD /f b fastapi",
                "OPTIONS /g b fastapi",
                "TRACE /h b fastapi",
                "GET /i c fastapi",
                "HEAD /i c fastapi",
                "GET /j c fastapi",
            ]
        );

        let routes = extract_routes(fastapi, &[]).unwrap();
        assert!(routes[0].is_dynamic && !routes[1].is_dynamic);
        assert_eq!(routes[0].evidence, "@api.get(\"/items/{id}\") on a");
    }

    #[test]
    fn other_forms_give_no_row() {
        let content = r#"
from flask import Flask
from unittest import mock
app = Flask(__name__)

@app.errorhandler(404)
@app.before_request
@app.cli.command("command")
@mock.patch("/patch")
@app.websocket("/ws")
@app.head("/flask-has-no-head")
@app.api_route("/flask-has-no-api-route")
def a(): pass

@app.route(f"/{NAME}/f")
@app.route(f"/{{id}}")
@app.route(b"/bytes")
@app.route(PREFIX + "/sum")
@app.route(PATH)
@app.route("/two" "/parts")
@app.route(("/parens"))
@app.route("/esc\x41")
@app.route("/methods-name", methods=METHODS)
@app.route("/methods-item", methods=["GET", OTHER])
@app.route("/methods-text", methods="POST")
@app.route("/kwargs", **options)
@app.route(*parts)
@app.route()
@app.route
def b(): pass

@self.app.route("/attribute")
@other.get("/unknown-name")
def c(): pass

app.add_url_rule("/rule", view_func=a)
app.add_api_route("/api-rule", a)

@app.route("/class")
class D: pass
"#;
        assert_eq!(rows(content), Vec::<String>::new());
    }

    #[test]
    fn the_object_says_the_framework() {
        let typed = r#"
def make(router: APIRouter, site: "Other", shop: flask.Blueprint = None):
    @router.get("/a")
    @shop.get("/b")
    @site.get("/c")
    def a(): pass
"#;
        assert_eq!(rows(typed), ["GET /a a fastapi", "GET /b a flask"]);

        let both_kinds = r#"
api = Flask(__name__)

@api.get("/a")
def a(): pass

api = FastAPI()

@api.get("/b")
def b(): pass
"#;
        assert_eq!(rows(both_kinds), ["GET /a a flask", "GET /b b fastapi"]);

        let routes = "@app.get(\"/a\")\ndef a(): pass\n@router.route(\"/b\")\ndef b(): pass\n";
        let neither = ["GET /a a fastapi", "GET /b b flask"];
        assert_eq!(rows(routes), neither);
        let both = format!("import flask\nimport fastapi\n{routes}");
        assert_eq!(rows(&both), neither);
        // FastAPI has no `route` here.
        let fastapi = format!("from fastapi import FastAPI\n{routes}");
        assert_eq!(rows(&fastapi), ["GET /a a fastapi"]);
        let flask = format!("from flask.views import View\n{routes}");
        assert_eq!(rows(&flask), ["GET /a a flask", "GET /b b flask"]);
    }

    #[test]
    fn the_prefix_is_what_the_file_says() {
        let flask = r#"
a = Blueprint("a", __name__, url_prefix="/a")
b = Blueprint("b", __name__, url_prefix="/b")
c = Blueprint("c", __name__)
twice = Blueprint("t", __name__)
name = Blueprint("n", __name__, url_prefix=PREFIX)
outer = Blueprint("o", __name__, url_prefix="/o")
inner = Blueprint("i", __name__, url_prefix="/i")

@a.get("/1")
def one(): pass
@b.get("/2")
def two(): pass
@c.get("/3")
def three(): pass
@twice.get("/4")
def four(): pass
@name.get("/5")
def five(): pass
@inner.get("/6")
def six(): pass

app.register_blueprint(a)
app.register_blueprint(b, url_prefix="/new")
app.register_blueprint(blueprint=c, url_prefix="/<lang>")
app.register_blueprint(twice, url_prefix="/x")
app.register_blueprint(twice, url_prefix="/y")
outer.register_blueprint(inner)
"#;
        assert_eq!(
            rows(flask),
            [
                "GET /1 one flask @/a",
                "GET /2 two flask @/new",
                "GET /3 three flask @/<lang>",
                "GET /4 four flask",
                "GET /5 five flask",
                "GET /6 six flask",
            ]
        );

        let fastapi = r#"
api = APIRouter(prefix="/api")
items = APIRouter(prefix="/items")
loose = APIRouter(prefix="/loose")
left = APIRouter(prefix="/l")
right = APIRouter(prefix="/r")
twice = APIRouter()
unknown = APIRouter(prefix="/u")
again = APIRouter(prefix="/one")
again = APIRouter(prefix="/two")
app = FastAPI()

@items.get("")
def one(): pass
@loose.get("/2")
def two(): pass
@left.get("/3")
def three(): pass
@twice.get("/4")
def four(): pass
@unknown.get("/5")
def five(): pass
@again.get("/6")
def six(): pass

api.include_router(items)
app.include_router(api, prefix="/v1")
left.include_router(right)
right.include_router(left)
app.include_router(twice, prefix="/x")
app.include_router(twice, prefix="/y")
app.include_router(unknown, prefix=settings.prefix)
"#;
        assert_eq!(
            rows(fastapi),
            [
                "GET  one fastapi @/v1/api/items",
                "GET /2 two fastapi @/loose",
                "GET /3 three fastapi",
                "GET /4 four fastapi",
                "GET /5 five fastapi",
                "GET /6 six fastapi",
            ]
        );

        // The loop can register any blueprint of the file.
        let looped = r#"
a = Blueprint("a", __name__, url_prefix="/a")

@a.get("/1")
def one(): pass

for b in [a]:
    app.register_blueprint(b, url_prefix="/x")
"#;
        assert_eq!(rows(looped), ["GET /1 one flask"]);

        // A parameter of the name is another object.
        let shadowed = r#"
router = APIRouter(prefix="/m")

def make(router: APIRouter):
    @router.get("/a")
    def a(): pass
"#;
        assert_eq!(rows(shadowed), ["GET /a a fastapi"]);
    }
}
