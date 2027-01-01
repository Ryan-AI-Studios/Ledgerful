use super::route_mounts::Mounts;
use crate::index::route_prefixes::AXUM_MARKS;
use crate::index::routes::{ExtractedRoute, FileRoutes};
use crate::index::symbols::Symbol;
use crate::index::syntax_tree::Surroundings;
use miette::{IntoDiagnostic, Result};
use tree_sitter::{Node, Parser};

/// A route, and for a builder route the `.route(..)` call that registers it.
type Found<'t> = (Option<Node<'t>>, ExtractedRoute);

pub fn extract_routes(content: &str, symbols: &[Symbol]) -> Result<Vec<ExtractedRoute>> {
    Ok(extract_file_routes(content, symbols)?.routes)
}

/// [`extract_routes`] with the mounts of routers of other files (0896).
pub fn extract_file_routes(content: &str, _symbols: &[Symbol]) -> Result<FileRoutes> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .into_diagnostic()?;

    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;
    let root = tree.root_node();

    let handler_info = collect_handler_info(root, content);
    let around = Surroundings::of(root);
    let mut found = Vec::new();

    collect_rust_routes(
        root,
        &mut Vec::new(),
        &around,
        content,
        &mut found,
        &handler_info,
    );

    // Without one of these words no router of another file is mounted.
    let may_mount = [".nest(", ".merge(", "Router"]
        .iter()
        .any(|word| content.contains(word));
    let mut mounts = (may_mount || found.iter().any(|(call, _)| call.is_some()))
        .then(|| Mounts::new(root, &around, content));
    let mut routes: Vec<ExtractedRoute> = found
        .into_iter()
        .map(|(call, mut route)| {
            if let Some(call) = call
                && let Some(mounts) = mounts.as_mut()
            {
                let (prefix, router) = mounts.place(call);
                // Composing across files, which covers Axum, reads it so too.
                if route.framework == "Axum" {
                    route.is_dynamic |= prefix
                        .as_deref()
                        .is_some_and(|prefix| prefix.contains(AXUM_MARKS));
                    route.router = router.map(str::to_string);
                }
                route.mount_prefix = prefix;
            }
            route
        })
        .collect();
    let linked = match mounts.as_mut() {
        Some(mounts) if may_mount => mounts.linked(),
        _ => Vec::new(),
    };

    routes.sort_by(|a, b| {
        a.path_pattern
            .cmp(&b.path_pattern)
            .then_with(|| a.method.cmp(&b.method))
            .then_with(|| a.framework.cmp(&b.framework))
            .then_with(|| a.handler_name.cmp(&b.handler_name))
    });

    Ok(FileRoutes {
        routes,
        mounts: linked,
    })
}

#[derive(Default, Debug)]
struct HandlerInfo {
    schemas: Vec<String>,
    is_secured: bool,
}

fn collect_handler_info(
    root: Node,
    content: &str,
) -> std::collections::HashMap<String, HandlerInfo> {
    let mut info_map = std::collections::HashMap::new();
    let mut stack = vec![root];

    while let Some(node) = stack.pop() {
        if node.kind() == "function_item"
            && let Some(name_node) = node.child_by_field_name("name")
        {
            let name = name_node
                .utf8_text(content.as_bytes())
                .unwrap_or("")
                .to_string();
            let mut info = HandlerInfo::default();

            if let Some(params_node) = node.child_by_field_name("parameters") {
                let mut pcursor = params_node.walk();
                for param in params_node.children(&mut pcursor) {
                    let param_text = param.utf8_text(content.as_bytes()).unwrap_or("");
                    // Detect Json<T>, Form<T>, Query<T>
                    if let Some(schema) = extract_schema_from_param(param_text) {
                        info.schemas.push(schema);
                    }
                    // Detect Auth extractors (heuristic: contains "Auth" or "Claims")
                    if param_text.contains("Auth")
                        || param_text.contains("Claims")
                        || param_text.contains("Session")
                    {
                        info.is_secured = true;
                    }
                }
            }
            info_map.insert(name, info);
        }

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }

    info_map
}

fn extract_schema_from_param(text: &str) -> Option<String> {
    if (text.contains("Json<") || text.contains("Form<") || text.contains("Query<"))
        && let Some(start) = text.find('<')
        && let Some(end) = text.find('>')
    {
        return Some(text[start + 1..end].to_string());
    }
    None
}

/// `above` holds the nodes above `node`, the root first: a chain of routes is
/// as deep as it is long.
fn collect_rust_routes<'t>(
    node: Node<'t>,
    above: &mut Vec<Node<'t>>,
    around: &Surroundings<'_>,
    content: &str,
    routes: &mut Vec<Found<'t>>,
    handler_info: &std::collections::HashMap<String, HandlerInfo>,
) {
    if node.kind() == "call_expression" {
        let function = node
            .child_by_field_name("function")
            .map(|f| f.utf8_text(content.as_bytes()).unwrap_or(""))
            .unwrap_or("");

        // Axum .route() — callee last segment, not substring (avoid false hits).
        if function == "route" || function.ends_with(".route") {
            extract_axum_route(&node, above, around, content, routes, handler_info);
        }
    }

    // Decorator-based routes (Actix/Rocket)
    if node.kind() == "function_item" {
        // Check children (for inner attributes or some parser versions)
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.kind() == "attribute_item"
                && let Some(route) = extract_decorator_route(
                    child.utf8_text(content.as_bytes()).unwrap_or(""),
                    &node,
                    around,
                    content,
                    handler_info,
                )
            {
                routes.push((None, route));
            }
        }

        // Check previous siblings (standard for outer attributes in many rust grammars)
        let mut prev = around.prev_sibling(node);
        while let Some(p) = prev {
            if p.kind() == "attribute_item" {
                // The route can stand above other attributes.
                if let Some(route) = extract_decorator_route(
                    p.utf8_text(content.as_bytes()).unwrap_or(""),
                    &node,
                    around,
                    content,
                    handler_info,
                ) {
                    routes.push((None, route));
                }
            } else if p.kind() == "line_comment" || p.kind() == "block_comment" {
                // skip
            } else {
                break;
            }
            prev = around.prev_sibling(p);
        }
    }

    above.push(node);
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_rust_routes(child, above, around, content, routes, handler_info);
    }
    above.pop();
}

fn call_callee_name(node: Node, content: &str) -> String {
    let Some(func) = node.child_by_field_name("function") else {
        return String::new();
    };
    if func.kind() == "field_expression"
        && let Some(field) = func.child_by_field_name("field")
    {
        return field
            .utf8_text(content.as_bytes())
            .unwrap_or("")
            .to_string();
    }
    func.utf8_text(content.as_bytes()).unwrap_or("").to_string()
}

fn enclosing_function_is_test(
    node: Node,
    above: &[Node],
    around: &Surroundings<'_>,
    content: &str,
) -> bool {
    std::iter::once(&node)
        .chain(above.iter().rev())
        .find(|n| n.kind() == "function_item")
        .is_some_and(|n| function_has_test_attrs(*n, around, content))
}

pub(super) fn function_has_test_attrs(
    fn_node: Node,
    around: &Surroundings<'_>,
    content: &str,
) -> bool {
    let mut cursor = fn_node.walk();
    for child in fn_node.children(&mut cursor) {
        if child.kind() == "attribute_item"
            && is_test_fn_attr(child.utf8_text(content.as_bytes()).unwrap_or(""))
        {
            return true;
        }
    }
    let mut prev = around.prev_sibling(fn_node);
    while let Some(p) = prev {
        if p.kind() == "attribute_item" {
            if is_test_fn_attr(p.utf8_text(content.as_bytes()).unwrap_or("")) {
                return true;
            }
        } else if p.kind() != "line_comment" && p.kind() != "block_comment" {
            break;
        }
        prev = around.prev_sibling(p);
    }
    false
}

fn is_test_fn_attr(text: &str) -> bool {
    let compact = text.replace(' ', "");
    compact.contains("#[test]") || compact.contains("#[test,") || compact.contains("tokio::test")
}

fn builder_layer_is_secured(route_node: Node, above: &[Node], content: &str) -> bool {
    let mut current = route_node;
    for &parent in above.iter().rev() {
        if parent.kind() == "let_declaration"
            || parent.kind() == "function_item"
            || parent.kind() == "source_file"
        {
            break;
        }
        if parent.kind() == "call_expression" {
            let callee = call_callee_name(parent, content);
            if (callee == "layer" || callee == "route_layer")
                && arrived_via_receiver(parent, current)
                && layer_args_look_secured(parent, content)
            {
                return true;
            }
        }
        current = parent;
    }
    false
}

/// The layers that the router expression puts on the route, and the prefix of
/// a `nest` that holds the expression.
fn router_calls(route_node: Node, above: &[Node], content: &str) -> Vec<String> {
    let text = |node: Node| node.utf8_text(content.as_bytes()).unwrap_or("");
    let mut calls = Vec::new();
    let mut current = route_node;
    for &parent in above.iter().rev() {
        if matches!(
            parent.kind(),
            "let_declaration" | "function_item" | "source_file"
        ) {
            break;
        }
        if parent.kind() == "call_expression" {
            let callee = call_callee_name(parent, content);
            if matches!(callee.as_str(), "layer" | "route_layer")
                && arrived_via_receiver(parent, current)
                && let Some(arguments) = parent.child_by_field_name("arguments")
            {
                calls.push(format!("{callee}{}", text(arguments)));
            }
            if callee == "nest" && !arrived_via_receiver(parent, current) {
                let mut cursor = current.walk();
                if let Some(prefix) = current.named_children(&mut cursor).next() {
                    calls.push(format!("nest {}", text(prefix)));
                }
            }
        }
        current = parent;
    }
    calls
}

/// All attributes of a function with a decorator route, also the ones that add
/// middleware.
fn attribute_texts(fn_node: Node, around: &Surroundings<'_>, content: &str) -> Vec<String> {
    let text = |node: Node| node.utf8_text(content.as_bytes()).unwrap_or("");
    let mut attributes = Vec::new();
    let mut cursor = fn_node.walk();
    for child in fn_node.children(&mut cursor) {
        if child.kind() == "attribute_item" {
            attributes.push(text(child).to_string());
        }
    }
    let mut previous = around.prev_sibling(fn_node);
    while let Some(node) = previous {
        match node.kind() {
            "attribute_item" => attributes.push(text(node).to_string()),
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        previous = around.prev_sibling(node);
    }
    attributes
}

fn arrived_via_receiver(call: Node, child: Node) -> bool {
    call.child_by_field_name("function")
        .is_some_and(|func| func.id() == child.id())
}

fn layer_args_look_secured(call: Node, content: &str) -> bool {
    let Some(args) = call.child_by_field_name("arguments") else {
        return false;
    };
    let mut stack = vec![args];
    while let Some(node) = stack.pop() {
        if node.kind() == "identifier" || node.kind() == "scoped_identifier" {
            let text = node.utf8_text(content.as_bytes()).unwrap_or("");
            let last = text.split("::").last().unwrap_or(text);
            if is_auth_arg_ident(last) {
                return true;
            }
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    false
}

fn is_auth_arg_ident(last_segment: &str) -> bool {
    matches!(
        last_segment,
        "token_layer" | "Auth" | "Claims" | "Session" | "auth"
    )
}

const HTTP_METHODS: &[&str] = &[
    "get", "post", "put", "delete", "patch", "options", "head", "trace",
];

/// The paths under which Axum's routing functions are written (0881).
const AXUM_PATHS: &[&str] = &["", "routing", "axum::routing", "::axum::routing"];
const ACTIX_PATHS: &[&str] = &["", "web", "actix_web::web", "::actix_web::web"];

/// The text of a node.
pub(super) fn text_of<'a>(node: Node, content: &'a str) -> &'a str {
    node.utf8_text(content.as_bytes()).unwrap_or("")
}

/// The arguments of a call, without comments.
pub(super) fn call_arguments(call: Node<'_>) -> Vec<Node<'_>> {
    let Some(arguments) = call.child_by_field_name("arguments") else {
        return Vec::new();
    };
    let mut cursor = arguments.walk();
    arguments
        .named_children(&mut cursor)
        .filter(|n| !matches!(n.kind(), "line_comment" | "block_comment"))
        .collect()
}

/// What a string literal says. `None` for anything else, also for a literal
/// with an escape: its text is not its value.
pub(super) fn literal_text(node: Node, content: &str) -> Option<String> {
    let text = text_of(node, content);
    let quoted = match node.kind() {
        "string_literal" if !text.contains('\\') => text,
        "raw_string_literal" => text.strip_prefix('r')?.trim_matches('#'),
        _ => return None,
    };
    let inner = quoted.strip_prefix('"')?.strip_suffix('"')?;
    Some(inner.to_string())
}

/// `x::<T>` without its type arguments.
fn without_type_arguments(node: Node<'_>) -> Node<'_> {
    if node.kind() == "generic_function"
        && let Some(function) = node.child_by_field_name("function")
    {
        return function;
    }
    node
}

/// One call of a method router.
struct RouterCall<'t, 'c> {
    name: &'c str,
    node: Node<'t>,
}

impl RouterCall<'_, '_> {
    /// The call without the chain in front of it.
    fn own_text(&self, content: &str) -> String {
        let arguments = self
            .node
            .child_by_field_name("arguments")
            .map_or("", |a| text_of(a, content));
        format!("{}{arguments}", self.name)
    }
}

/// The calls of the chain `expression`, the start first, and the path in front
/// of the name of the start. A loop: a chain can be long.
fn router_chain<'t, 'c>(
    expression: Node<'t>,
    content: &'c str,
) -> Option<(String, Vec<RouterCall<'t, 'c>>)> {
    let mut calls = Vec::new();
    let mut current = expression;
    loop {
        if current.kind() != "call_expression" {
            return None;
        }
        let function = without_type_arguments(current.child_by_field_name("function")?);
        if function.kind() == "field_expression" {
            calls.push(RouterCall {
                name: text_of(function.child_by_field_name("field")?, content),
                node: current,
            });
            current = function.child_by_field_name("value")?;
            continue;
        }
        let (path, name) = match function.kind() {
            "identifier" => (String::new(), text_of(function, content)),
            "scoped_identifier" => (
                function
                    .child_by_field_name("path")
                    .map_or("", |p| text_of(p, content))
                    .split_whitespace()
                    .collect(),
                text_of(function.child_by_field_name("name")?, content),
            ),
            _ => return None,
        };
        calls.push(RouterCall {
            name,
            node: current,
        });
        calls.reverse();
        return Some((path, calls));
    }
}

/// The method and the place of the handler among the arguments that a call of
/// an Axum method router registers. `None` for a call that adds no route.
fn axum_route_of(call: &RouterCall, content: &str) -> Option<(String, Option<usize>)> {
    let is_method = |name: &str| HTTP_METHODS.contains(&name) || name == "any";
    if is_method(call.name) {
        return Some((call.name.to_uppercase(), Some(0)));
    }
    if let Some(method) = call.name.strip_suffix("_service")
        && is_method(method)
    {
        return Some((method.to_uppercase(), None));
    }
    if call.name != "on" {
        return None;
    }
    // Only one constant: `MethodFilter::GET`.
    let filter = *call_arguments(call.node).first()?;
    if filter.kind() != "scoped_identifier" {
        return None;
    }
    let path = text_of(filter.child_by_field_name("path")?, content);
    let method = text_of(filter.child_by_field_name("name")?, content);
    (path.rsplit("::").next().map(str::trim) == Some("MethodFilter")
        && HTTP_METHODS.iter().any(|m| m.to_uppercase() == method))
    .then(|| (method.to_string(), Some(1)))
}

/// The name of a handler, if it has one, and how the evidence shows it.
fn handler_of(argument: Option<Node>, content: &str) -> (Option<String>, String) {
    let Some(argument) = argument else {
        return (None, " -> unknown".to_string());
    };
    let argument = without_type_arguments(argument);
    let name = match argument.kind() {
        "identifier" => Some(text_of(argument, content)),
        "scoped_identifier" => argument
            .child_by_field_name("name")
            .map(|n| text_of(n, content)),
        "closure_expression" => return (None, " -> <closure>".to_string()),
        _ => None,
    };
    match name {
        Some(name) => (Some(name.to_string()), format!(" -> {name}")),
        None => (None, " -> <not_identifier>".to_string()),
    }
}

/// One row of a `.route(..)` call, before its mount prefix.
struct MethodRoute {
    method: String,
    label: String,
    handler: Option<String>,
    suffix: String,
    framework: &'static str,
    arguments: Vec<String>,
}

/// The routes that the method router `expression` registers (0881). Nothing
/// for an expression that does not start with a routing function: `.get(..)`
/// of any other value is no route.
fn method_routes(expression: Node, content: &str) -> Vec<MethodRoute> {
    let Some((path, calls)) = router_chain(expression, content) else {
        return Vec::new();
    };
    let Some(start) = calls.first() else {
        return Vec::new();
    };

    // Actix: `web::get().to(handler)`. Axum's `get` always has an argument.
    if HTTP_METHODS.contains(&start.name)
        && ACTIX_PATHS.contains(&path.as_str())
        && call_arguments(start.node).is_empty()
    {
        let Some(to) = calls.iter().find(|call| call.name == "to") else {
            return Vec::new();
        };
        let (handler, suffix) = handler_of(call_arguments(to.node).first().copied(), content);
        return vec![MethodRoute {
            method: start.name.to_uppercase(),
            label: start.name.to_string(),
            handler,
            suffix,
            framework: "Actix",
            arguments: vec![text_of(expression, content).to_string()],
        }];
    }

    let base = start.name.strip_suffix("_service").unwrap_or(start.name);
    if !AXUM_PATHS.contains(&path.as_str())
        || !(HTTP_METHODS.contains(&base) || base == "any" || base == "on")
    {
        return Vec::new();
    }

    // From the outside in: a layer counts for the routes in front of it.
    let mut after = Vec::new();
    let mut routes = Vec::new();
    for (index, call) in calls.iter().enumerate().rev() {
        let own = if index == 0 {
            text_of(call.node, content).to_string()
        } else {
            call.own_text(content)
        };
        let Some((method, place)) = axum_route_of(call, content) else {
            after.push(own);
            continue;
        };
        let (handler, suffix) = match place {
            Some(place) => handler_of(call_arguments(call.node).get(place).copied(), content),
            None => (None, " -> unknown".to_string()),
        };
        let mut arguments = vec![own];
        arguments.extend(after.iter().rev().cloned());
        routes.push(MethodRoute {
            method,
            label: call.name.to_string(),
            handler,
            suffix,
            framework: "Axum",
            arguments,
        });
    }
    routes
}

fn extract_axum_route<'t>(
    call_node: &Node<'t>,
    above: &[Node<'t>],
    around: &Surroundings<'_>,
    content: &str,
    routes: &mut Vec<Found<'t>>,
    handler_info: &std::collections::HashMap<String, HandlerInfo>,
) {
    let is_route_method = call_node
        .child_by_field_name("function")
        .filter(|f| f.kind() == "field_expression")
        .and_then(|f| f.child_by_field_name("field"))
        .is_some_and(|field| text_of(field, content) == "route");
    let arguments = call_arguments(*call_node);
    let [path, method_router] = arguments[..] else {
        return;
    };
    let Some(path) = literal_text(path, content).filter(|_| is_route_method) else {
        return;
    };
    let found = method_routes(method_router, content);
    if found.is_empty() {
        return;
    }

    let router_has_auth = builder_layer_is_secured(*call_node, above, content);
    let route_source = if enclosing_function_is_test(*call_node, above, around, content) {
        "TEST"
    } else {
        "BUILDER"
    };
    let router_calls = router_calls(*call_node, above, content);

    for row in found {
        let info = row.handler.as_ref().and_then(|h| handler_info.get(h));
        let auth_reqs = (router_has_auth || info.is_some_and(|i| i.is_secured))
            .then(|| vec!["secured".to_string()]);

        routes.push((
            Some(*call_node),
            ExtractedRoute {
                method: row.method,
                path_pattern: path.clone(),
                handler_name: row.handler.unwrap_or_else(|| "unknown".to_string()),
                framework: row.framework.to_string(),
                route_source: route_source.to_string(),
                mount_prefix: None,
                is_dynamic: path.contains(AXUM_MARKS),
                route_confidence: 0.9,
                evidence: format!("{}({}){}", row.label, path, row.suffix),
                auth_requirements: auth_reqs,
                schema_refs: info.map(|i| i.schemas.clone()),
                owning_service: None,
                consumers: None,
                arguments: row.arguments,
                router_calls: router_calls.clone(),
                router: None,
            },
        ));
    }
}

fn extract_decorator_route(
    attr_text: &str,
    fn_node: &Node,
    around: &Surroundings<'_>,
    content: &str,
    handler_info: &std::collections::HashMap<String, HandlerInfo>,
) -> Option<ExtractedRoute> {
    let text = attr_text.to_lowercase();
    // `#[get("/x")]` or `#[actix_web::get("/x")]`; `#[trace]` is no route.
    let (name, _) = text.split_once('(')?;
    let name = name.trim_start_matches(['#', '[', ' ']);
    // `#[doc = "see http::get(url)"]` holds a call in a string.
    if name.contains('"') {
        return None;
    }
    let name = name.rsplit("::").next().unwrap_or(name).trim();
    // The first string is the path; `data` or `guard` can follow.
    let path = attr_text.split('"').nth(1)?.to_string();
    for &method in HTTP_METHODS {
        if name == method {
            let name_node = fn_node.child_by_field_name("name")?;
            let handler = name_node
                .utf8_text(content.as_bytes())
                .unwrap_or("")
                .to_string();
            let info = handler_info.get(&handler);

            let auth = if let Some(i) = info
                && i.is_secured
            {
                Some(vec!["secured".to_string()])
            } else {
                None
            };
            let schemas = info.map(|i| i.schemas.clone());

            let framework = if text.contains("actix") {
                "Actix"
            } else if text.contains("rocket") {
                "Rocket"
            } else {
                "Actix" // Default for decorators for now to satisfy existing tests
            };

            let route_source = if function_has_test_attrs(*fn_node, around, content) {
                "TEST"
            } else {
                "DECORATOR"
            };

            return Some(ExtractedRoute {
                method: method.to_uppercase(),
                path_pattern: path.clone(),
                handler_name: handler,
                framework: framework.to_string(),
                route_source: route_source.to_string(),
                mount_prefix: None,
                is_dynamic: path.contains('{') || path.contains('<') || path.contains(':'),
                route_confidence: 0.95,
                evidence: attr_text.to_string(),
                auth_requirements: auth,
                schema_refs: schemas,
                owning_service: None,
                consumers: None,
                arguments: attribute_texts(*fn_node, around, content),
                router_calls: Vec::new(),
                router: None,
            });
        }
    }
    None
}

#[cfg(test)]
mod routes_unwrap_tests {
    use super::*;
    use tree_sitter::Parser;

    #[test]
    fn routes_axum_route_without_arguments_skips_without_panic() {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .expect("rust grammar");
        let source = "fn build() { let _ = route(); }";
        let tree = parser.parse(source, None).expect("parse");
        let call = tree
            .root_node()
            .descendant_for_byte_range(source.find("route").unwrap(), source.len())
            .expect("route call");
        let mut routes = Vec::new();
        let around = Surroundings::of(tree.root_node());
        extract_axum_route(
            &call,
            &[],
            &around,
            source,
            &mut routes,
            &Default::default(),
        );
        assert!(routes.is_empty());
    }

    #[test]
    fn a_route_attribute_is_found_above_other_attributes() {
        let source = r#"
            #[actix_web::get("/users")]
            #[instrument(name = "get users")]
            #[trace]
            async fn list_users() {}

            #[trace]
            #[doc = "see reqwest::get(url)"]
            fn helper() {}

            #[rocket::post(
                "/items/<id>", data = "<item>"
            )]
            fn add_item() {}
        "#;
        let routes = extract_routes(source, &[]).expect("extract");
        let found: Vec<_> = routes
            .iter()
            .map(|r| (r.method.as_str(), r.path_pattern.as_str()))
            .collect();
        assert_eq!(found, [("POST", "/items/<id>"), ("GET", "/users")]);
        assert_eq!(routes[0].handler_name, "add_item");
        assert_eq!(routes[1].handler_name, "list_users");
    }

    #[test]
    fn axum_nest_sets_mount_prefix() {
        let content = r#"
            pub fn router() -> Router {
                let api_router = Router::new()
                    .route("/session", get(session_handler))
                    .route("/endpoints/changed", get(endpoints_changed_handler));
                let api_public = Router::new().route("/session/exchange", post(exchange));
                let mut app = Router::new()
                    .route("/health", get(health_handler))
                    .nest("/api", api_router.merge(api_public))
                    .nest_service("/_next", ServeDir::new("."));
                app
            }
        "#;
        let routes = extract_routes(content, &[]).expect("extract");
        let session = routes
            .iter()
            .find(|r| r.path_pattern == "/session")
            .expect("session");
        let changed = routes
            .iter()
            .find(|r| r.path_pattern == "/endpoints/changed")
            .expect("changed");
        let exchange = routes
            .iter()
            .find(|r| r.path_pattern == "/session/exchange")
            .expect("exchange");
        let health = routes
            .iter()
            .find(|r| r.path_pattern == "/health")
            .expect("health");
        assert_eq!(session.mount_prefix.as_deref(), Some("/api"));
        assert_eq!(changed.mount_prefix.as_deref(), Some("/api"));
        assert_eq!(exchange.mount_prefix.as_deref(), Some("/api"));
        assert_eq!(health.mount_prefix, None);
        assert!(
            routes
                .iter()
                .all(|r| r.mount_prefix.as_deref() != Some("/_next")),
            "nest_service must not set a route prefix"
        );
    }

    #[test]
    fn axum_test_fn_route_source_is_test() {
        let content = r#"
            #[tokio::test]
            async fn probe_route() {
                let app = Router::new().route("/probe", get(|| async { "ok" }));
            }
        "#;
        let routes = extract_routes(content, &[]).expect("extract");
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].path_pattern, "/probe");
        assert_eq!(routes[0].route_source, "TEST");
        assert_eq!(routes[0].handler_name, "unknown");
        assert!(
            routes[0].evidence.contains("-> <closure>"),
            "closure evidence: {}",
            routes[0].evidence
        );
    }

    #[test]
    fn axum_health_not_secured_by_comment() {
        let content = r#"
            pub fn router() -> Router {
                // `/events` inherits token_layer. Do not skip Bearer auth.
                let api_router = Router::new()
                    .route("/session", get(session_handler))
                    .route_layer(middleware::from_fn_with_state(state.clone(), token_layer));
                let mut app = Router::new()
                    .route("/health", get(health_handler))
                    .nest("/api", api_router)
                    .layer(local_cors());
                app
            }
        "#;
        let routes = extract_routes(content, &[]).expect("extract");
        let health = routes
            .iter()
            .find(|r| r.path_pattern == "/health")
            .expect("health");
        assert_eq!(
            health.auth_requirements, None,
            "comment + sibling token_layer + local_cors must not secure /health: {:?}",
            health.auth_requirements
        );
    }

    #[test]
    fn axum_route_layer_on_same_builder_is_inferred() {
        let content = r#"
            pub fn router() -> Router {
                let api_router = Router::new()
                    .route("/session", get(session_handler))
                    .route_layer(middleware::from_fn_with_state(state.clone(), token_layer));
                let mut app = Router::new()
                    .route("/health", get(health_handler))
                    .nest("/api", api_router);
                app
            }
        "#;
        let routes = extract_routes(content, &[]).expect("extract");
        let session = routes
            .iter()
            .find(|r| r.path_pattern == "/session")
            .expect("session");
        let health = routes
            .iter()
            .find(|r| r.path_pattern == "/health")
            .expect("health");
        assert_eq!(
            session.auth_requirements.as_deref(),
            Some(["secured".to_string()].as_slice())
        );
        assert_eq!(health.auth_requirements, None);
    }

    #[test]
    fn axum_inline_nest_route_layer_does_not_secure_outer_health() {
        let content = r#"
            pub fn router() -> Router {
                let mut app = Router::new()
                    .route("/health", get(health_handler))
                    .nest("/api", Router::new()
                        .route("/session", get(session_handler))
                        .route_layer(middleware::from_fn_with_state(state.clone(), token_layer)));
                app
            }
        "#;
        let routes = extract_routes(content, &[]).expect("extract");
        let session = routes
            .iter()
            .find(|r| r.path_pattern == "/session")
            .expect("session");
        let health = routes
            .iter()
            .find(|r| r.path_pattern == "/health")
            .expect("health");
        assert_eq!(
            session.auth_requirements.as_deref(),
            Some(["secured".to_string()].as_slice())
        );
        assert_eq!(
            health.auth_requirements, None,
            "inline nest route_layer must not secure sibling /health: {:?}",
            health.auth_requirements
        );
    }

    #[test]
    fn axum_route_after_route_layer_is_not_secured() {
        let content = r#"
            pub fn router() -> Router {
                let api_router = Router::new()
                    .route("/session", get(session_handler))
                    .route_layer(middleware::from_fn_with_state(state.clone(), token_layer))
                    .route("/later", get(later_handler));
                api_router
            }
        "#;
        let routes = extract_routes(content, &[]).expect("extract");
        let session = routes
            .iter()
            .find(|r| r.path_pattern == "/session")
            .expect("session");
        let later = routes
            .iter()
            .find(|r| r.path_pattern == "/later")
            .expect("later");
        assert_eq!(
            session.auth_requirements.as_deref(),
            Some(["secured".to_string()].as_slice())
        );
        assert_eq!(
            later.auth_requirements, None,
            "route registered after route_layer must not inherit it: {:?}",
            later.auth_requirements
        );
    }

    /// Method, path with prefix, handler and framework of each row.
    fn rows(content: &str) -> Vec<String> {
        extract_routes(content, &[])
            .expect("extract")
            .iter()
            .map(|r| {
                let prefix = r
                    .mount_prefix
                    .as_deref()
                    .map(|p| format!("{p} + "))
                    .unwrap_or_default();
                format!(
                    "{} {prefix}{} {} {}",
                    r.method, r.path_pattern, r.handler_name, r.framework
                )
            })
            .collect()
    }

    fn app(route: &str) -> String {
        format!("fn app() -> Router {{\n    Router::new(){route}\n}}\n")
    }

    #[test]
    fn each_listed_form_of_a_method_router_is_read() {
        let cases: &[(&str, &[&str])] = &[
            (r#".route("/x", get(list))"#, &["GET /x list Axum"]),
            (
                r#".route("/x", get(list).post(create).delete(handlers::delete_user))"#,
                &[
                    "DELETE /x delete_user Axum",
                    "GET /x list Axum",
                    "POST /x create Axum",
                ],
            ),
            (
                r#".route("/x", post(handlers::delete_user))"#,
                &["POST /x delete_user Axum"],
            ),
            (r#".route("/x", routing::put(a))"#, &["PUT /x a Axum"]),
            (
                r#".route("/x", axum::routing::patch(a).head(b).options(c).trace(d))"#,
                &[
                    "HEAD /x b Axum",
                    "OPTIONS /x c Axum",
                    "PATCH /x a Axum",
                    "TRACE /x d Axum",
                ],
            ),
            (r#".route("/x", any(list::<S>))"#, &["ANY /x list Axum"]),
            (
                r#".route("/x", get(list).with_state(1))"#,
                &["GET /x list Axum"],
            ),
            (
                r#".route("/x", post(create).layer::<L>(x).fallback(other))"#,
                &["POST /x create Axum"],
            ),
            (
                r#".route("/x", get(|| async { "x" }).post(create))"#,
                &["GET /x unknown Axum", "POST /x create Axum"],
            ),
            (
                r#".route("/x", get_service(files).post_service(other))"#,
                &["GET /x unknown Axum", "POST /x unknown Axum"],
            ),
            (
                r#".route("/x", on(MethodFilter::GET, a).on(routing::MethodFilter::PUT, b))"#,
                &["GET /x a Axum", "PUT /x b Axum"],
            ),
            (r##".route(r#"/x"#, /* why */ get(a))"##, &["GET /x a Axum"]),
            (r#".route("/x", web::get().to(h))"#, &["GET /x h Actix"]),
        ];
        for (route, expected) in cases {
            assert_eq!(rows(&app(route)), *expected, "{route}");
        }
        let routes = extract_routes(&app(r#".route("/x", get(a).post(b))"#), &[]).expect("extract");
        assert_eq!(routes[0].evidence, "get(/x) -> a");
        assert_eq!(routes[1].evidence, "post(/x) -> b");
    }

    #[test]
    fn a_form_that_is_not_listed_gives_no_row_or_no_name() {
        for route in [
            r#".route(PATH, get(a))"#,
            r#".route(&format!("/{x}"), get(a))"#,
            r#".route("/a\n", get(a))"#,
            r#".route("/x", method_router)"#,
            r#".route("/x", method_router.post(a))"#,
            r#".route("/x", handlers.get("name"))"#,
            r#".route("/x", handlers::get())"#,
            r#".route("/x", build().post(a))"#,
            r#".route("/x", on(filter, a))"#,
            r#".route("/x", on(MethodFilter::GET.or(MethodFilter::POST), a))"#,
            r#".route("/x", web::get())"#,
        ] {
            assert_eq!(rows(&app(route)), Vec::<String>::new(), "{route}");
        }
        assert_eq!(
            rows(&app(r#".route("/x", get(state.handler()))"#)),
            ["GET /x unknown Axum"]
        );
    }

    #[test]
    fn a_prefix_is_set_only_when_the_file_says_it() {
        let inner = r#"Router::new().route("/c", get(h))"#;
        let cases: &[(String, &str)] = &[
            (
                format!("fn app() -> Router {{ let a = {inner}; Router::new().nest(\"/v1\", a) }}"),
                "/v1 + /c",
            ),
            (
                format!(
                    "fn app() -> Router {{ let a = {inner}; let a = a.layer(x); \
                     let mut r = Router::new().nest(\"/v1\", a); r = r.layer(y); r }}"
                ),
                "/v1 + /c",
            ),
            (
                format!("fn app() -> Router {{ Router::new().nest(\"/v1\", {inner}) }}"),
                "/v1 + /c",
            ),
            (
                format!(
                    "fn app() -> Router {{ Router::new().nest(\"/v1\", sub()) }}\n\
                     fn sub() -> Router {{ {inner} }}"
                ),
                "/v1 + /c",
            ),
            (
                format!(
                    "fn app() -> Router {{ Router::new().nest(\"/a\", mid()) }}\n\
                     fn mid() -> Router {{ Router::new().nest(\"/b\", sub()) }}\n\
                     fn sub() -> Router {{ {inner} }}"
                ),
                "/a/b + /c",
            ),
            (
                format!(
                    "fn app() -> Router {{ Router::new().nest(\"/a\", \
                     Router::new().nest(\"/b\", {inner})) }}"
                ),
                "/a/b + /c",
            ),
            (
                format!(
                    "async fn main() {{ let a = {inner}; \
                     let app = Router::new().nest(\"/v1\", a); \
                     axum::serve(listener, app).await.unwrap(); }}"
                ),
                "/v1 + /c",
            ),
            // A later variable of the name is another one.
            (
                format!(
                    "fn app() -> Router {{ let a = {inner}; \
                     let a = Router::new().nest(\"/v1\", a); a.layer(x) }}"
                ),
                "/v1 + /c",
            ),
            (
                format!(
                    "fn app() -> Router {{ let a = {inner}; \
                     let b = {{ let a = other(); Router::new().nest(\"/v1\", a) }}; \
                     Router::new().merge(b).nest(\"/v2\", a) }}"
                ),
                "/v2 + /c",
            ),
            // Nested twice, with other prefixes.
            (
                format!(
                    "fn app() -> Router {{ let a = {inner}; \
                     Router::new().nest(\"/v1\", a.clone()).nest(\"/v2\", a) }}"
                ),
                "/c",
            ),
            (
                format!(
                    "fn app() -> Router {{ Router::new().nest(\"/v1\", sub()).nest(\"/v2\", sub()) }}\n\
                     fn sub() -> Router {{ {inner} }}"
                ),
                "/c",
            ),
            // Merged at the root and nested.
            (
                format!(
                    "fn app() -> Router {{ let a = {inner}; \
                     Router::new().merge(a.clone()).nest(\"/v1\", a) }}"
                ),
                "/c",
            ),
            // The prefix is not a literal.
            (
                format!(
                    "fn app() -> Router {{ Router::new().nest(\"/a\", \
                     Router::new().nest(PREFIX, {inner})) }}"
                ),
                "/c",
            ),
            // Another function has a variable of the same name.
            (
                format!(
                    "fn app() -> Router {{ let a = {inner}; a }}\n\
                     fn other(a: Router) -> Router {{ Router::new().nest(\"/v1\", a) }}"
                ),
                "/c",
            ),
            // Also mounted from outside of its module.
            (
                format!(
                    "mod api {{ pub fn sub() -> Router {{ {inner} }}\n\
                     pub fn all() -> Router {{ Router::new().nest(\"/v1\", sub()) }} }}\n\
                     fn app() -> Router {{ Router::new().nest(\"/v2\", api::sub()) }}"
                ),
                "/c",
            ),
            // The function of another file has the same name.
            (
                format!(
                    "fn app() -> Router {{ Router::new().nest(\"/v1\", sub()).nest(\"/v2\", api::sub()) }}\n\
                     fn sub() -> Router {{ {inner} }}"
                ),
                "/v1 + /c",
            ),
            // Functions that can fail.
            (
                format!(
                    "fn app() -> Result<Router> {{ Ok(Router::new().nest(\"/v1\", sub()?)) }}\n\
                     fn sub() -> Result<Router> {{ Ok({inner}) }}"
                ),
                "/v1 + /c",
            ),
            (
                format!(
                    "fn app() -> Router {{ Router::new().nest(\"/v1\", sub().unwrap()) }}\n\
                     fn sub() -> Result<Router> {{ Ok({inner}) }}"
                ),
                "/v1 + /c",
            ),
            // The function is also given away as a value.
            (
                format!(
                    "fn app() -> Router {{ Router::new().nest(\"/v1\", sub()).merge(wrap(sub)) }}\n\
                     fn sub() -> Router {{ {inner} }}"
                ),
                "/c",
            ),
            // A variable with the name of the function is not the function.
            (
                format!(
                    "fn app() -> Router {{ let sub = sub(); Router::new().nest(\"/v1\", sub) }}\n\
                     fn sub() -> Router {{ {inner} }}"
                ),
                "/v1 + /c",
            ),
            // A test calls it by a path and has a function of the same name.
            (
                format!(
                    "fn app() -> Router {{ Router::new().nest(\"/v1\", sub()) }}\n\
                     fn sub() -> Router {{ {inner} }}\n\
                     #[cfg(test)]\nmod tests {{ use super::{{sub, app}}; \
                     fn sub() {{}} fn t() {{ super::sub(); }} }}"
                ),
                "/v1 + /c",
            ),
            // A test that nests the router says nothing.
            (
                format!(
                    "fn sub() -> Router {{ {inner} }}\n\
                     #[cfg(test)]\nmod tests {{ fn t() -> Router {{ \
                     Router::new().nest(\"/v1\", sub()) }} }}"
                ),
                "/c",
            ),
        ];
        for (content, expected) in cases {
            assert_eq!(
                rows(content),
                [format!("GET {expected} h Axum")],
                "{content}"
            );
        }
    }

    /// Each mount of a router of another file: parent, path and prefix.
    fn mounts(content: &str) -> Vec<String> {
        extract_file_routes(content, &[])
            .expect("extract")
            .mounts
            .iter()
            .map(|m| {
                format!(
                    "{} {}::{} {}",
                    m.parent.as_deref().unwrap_or("-"),
                    m.module,
                    m.name,
                    m.prefix.as_deref().unwrap_or("?")
                )
            })
            .collect()
    }

    /// `body` returns a router from `app`.
    fn mounting(head: &str, body: &str) -> Vec<String> {
        mounts(&format!("{head}\nfn app() -> Router {{ {body} }}\n"))
    }

    #[test]
    fn a_router_of_another_file_is_a_mount() {
        let cases: &[(&str, &str, &[&str])] = &[
            (
                "mod handlers;",
                r#"Router::new().nest("/api", handlers::router())"#,
                &["app self::handlers::router /api"],
            ),
            (
                "",
                r#"Router::new().nest("/api", crate::web::users::router(state, 1))"#,
                &["app crate::web::users::router /api"],
            ),
            (
                "",
                r#"Router::new().nest("/api", super::users::router::<S>())"#,
                &["app super::users::router /api"],
            ),
            (
                "use crate::handlers;",
                r#"Router::new().nest("/api", handlers::router())"#,
                &["app crate::handlers::router /api"],
            ),
            (
                "use crate::handlers::router as api;",
                r#"Router::new().nest("/api", api())"#,
                &["app crate::handlers::router /api"],
            ),
            (
                "use crate::{web::{self, admin::router}};",
                r#"Router::new().nest("/w", web::router()).nest("/a", router())"#,
                &[
                    "app crate::web::router /w",
                    "app crate::web::admin::router /a",
                ],
            ),
            (
                "mod api;\nuse api::users;",
                r#"Router::new().nest("/u", users::router())"#,
                &["app self::api::users::router /u"],
            ),
            (
                "use crate::web;\nuse web::users as people;",
                r#"Router::new().nest("/u", people::router())"#,
                &["app crate::web::users::router /u"],
            ),
            (
                "mod handlers;",
                "Router::new().merge(handlers::router())",
                &["app self::handlers::router "],
            ),
            // Returned as it is.
            (
                "mod handlers;",
                "handlers::router().layer(layer)",
                &["app self::handlers::router "],
            ),
            (
                "mod handlers;",
                r#"let users = handlers::router(); Router::new().nest("/u", users)"#,
                &["app self::handlers::router /u"],
            ),
            (
                "mod handlers;",
                r#"Router::new().nest("/a", Router::new().nest("/b", handlers::router()))"#,
                &["app self::handlers::router /a/b"],
            ),
            // Two places.
            (
                "mod handlers;",
                r#"Router::new().nest("/a", handlers::router()).nest("/b", handlers::router())"#,
                &[
                    "app self::handlers::router /a",
                    "app self::handlers::router /b",
                ],
            ),
            // Places that are not told.
            (
                "mod handlers;",
                r#"let a = handlers::router(); Router::new().nest("/a", a.clone()).nest("/b", a)"#,
                &["- self::handlers::router ?"],
            ),
            (
                "mod handlers;",
                "Router::new().nest(PREFIX, handlers::router())",
                &["- self::handlers::router ?"],
            ),
            (
                "mod handlers;",
                r#"Router::new().nest("/a", wrap(handlers::router()))"#,
                &["- self::handlers::router ?"],
            ),
            (
                "mod handlers;",
                "Router::new().merge(wrap(handlers::router()))",
                &["- self::handlers::router ?"],
            ),
            (
                "mod handlers;",
                r#"Router::new().nest_service("/a", handlers::router())"#,
                &["- self::handlers::router ?"],
            ),
        ];
        for (head, body, expected) in cases {
            assert_eq!(mounting(head, body), *expected, "{head} {body}");
        }
    }

    #[test]
    fn a_mount_in_a_result_or_in_main() {
        assert_eq!(
            mounts(
                "mod handlers;\nfn app() -> Result<Router> {\n\
                 Ok(Router::new().nest(\"/a\", handlers::router()?))\n}\n"
            ),
            ["app self::handlers::router /a"]
        );
        assert_eq!(
            mounts(
                "mod handlers;\nasync fn main() {\n\
                 let app = Router::new().nest(\"/a\", handlers::router());\n\
                 axum::serve(listener, app).await.unwrap();\n}\n"
            ),
            ["- self::handlers::router /a"]
        );
        // A method can be called from anywhere.
        assert_eq!(
            mounts(
                "mod handlers;\nimpl App {\n fn router() -> Router {\n\
                 Router::new().nest(\"/a\", handlers::router())\n }\n}\n"
            ),
            ["- self::handlers::router ?"]
        );
    }

    #[test]
    fn a_mount_only_for_tests_counts_for_nothing() {
        for only in [
            "#[cfg(test)]\nfn test_app() -> Router { Router::new().nest(\"/t\", handlers::router()) }",
            "/// Docs.\n#[cfg( test )]\n#[allow(dead_code)]\n// Why.\nfn t() -> Router { Router::new().merge(handlers::router()) }",
            "#[cfg(test)]\nimpl App { fn t() -> Router { Router::new().nest(\"/t\", handlers::router()) } }",
            "#[cfg(test)]\nmod t { fn t() -> Router { Router::new().nest(\"/t\", crate::handlers::router()) } }",
            "mod t {\n    //! Docs.\n    #![allow(dead_code)]\n    #![cfg(test)]\n    fn t() -> Router { Router::new().nest(\"/t\", crate::handlers::router()) } }",
            "fn other() {\n    #[cfg(test)]\n    let _t: Router = Router::new().nest(\"/t\", handlers::router());\n}",
        ] {
            let content = format!(
                "mod handlers;\nfn app() -> Router {{ Router::new().nest(\"/a\", handlers::router()) }}\n{only}\n"
            );
            assert_eq!(
                mounts(&content),
                ["app self::handlers::router /a"],
                "{only}"
            );
        }
        assert!(
            mounts(
                "// Copyright.\n#![cfg(test)]\nfn t() -> Router {\n\
                 Router::new().nest(\"/t\", crate::handlers::router())\n}\n"
            )
            .is_empty()
        );
        // Code without the tests is the program.
        assert_eq!(
            mounts(
                "mod handlers;\n#[cfg(not(test))]\nfn app() -> Router {\n\
                 Router::new().nest(\"/a\", handlers::router())\n}\n"
            ),
            ["app self::handlers::router /a"]
        );
    }

    #[test]
    fn what_is_no_mount_of_another_file() {
        let cases: &[(&str, &str)] = &[
            // Another crate.
            ("", r#"Router::new().nest("/a", other::router())"#),
            (
                "use other::api;",
                r#"Router::new().nest("/a", api::router())"#,
            ),
            // An inline module, also under the name of a file.
            (
                "mod api { pub fn router() -> Router { Router::new() } }",
                r#"Router::new().nest("/a", api::router())"#,
            ),
            (
                "#[path = \"x.rs\"]\nmod api;",
                r#"Router::new().nest("/a", api::router())"#,
            ),
            // A function of this file.
            (
                "fn sub() -> Router { Router::new() }",
                r#"Router::new().nest("/a", sub()).nest("/b", self::sub())"#,
            ),
            // Methods.
            (
                "use crate::web::Api;",
                r#"Router::new().nest("/a", self.router()).nest("/b", state.api.router())"#,
            ),
            // No router comes of it.
            (
                "mod config;",
                "let settings = config::load(); Router::new().with_state(settings)",
            ),
            (
                "mod config;",
                r#"Router::new().route("/a", config::handler()).layer(config::layer())"#,
            ),
        ];
        for (head, body) in cases {
            assert_eq!(mounting(head, body), Vec::<String>::new(), "{head} {body}");
        }
        for content in [
            "mod handlers;\nfn start() { axum::serve(listener, handlers::router()); }\n",
            "mod handlers;\n#[cfg(test)]\nmod tests {\n fn app() -> Router {\n\
             Router::new().nest(\"/t\", crate::handlers::router())\n }\n}\n",
            "mod handlers;\n#[tokio::test]\nasync fn t() {\n\
             let app = Router::new().nest(\"/t\", handlers::router());\n}\n",
        ] {
            assert_eq!(mounts(content), Vec::<String>::new(), "{content}");
        }
    }

    #[test]
    fn a_route_names_the_function_under_which_it_leaves_its_file() {
        let router = |content: &str| -> Vec<(Option<String>, Option<String>)> {
            extract_routes(content, &[])
                .expect("extract")
                .into_iter()
                .map(|r| (r.mount_prefix, r.router))
                .collect()
        };
        let some = |text: &str| Some(text.to_string());
        let inner = r#"Router::new().route("/c", get(h))"#;
        assert_eq!(
            router(&format!("pub fn router() -> Router {{ {inner} }}")),
            [(None, some("router"))]
        );
        assert_eq!(
            router(&format!(
                "pub fn router() -> Router {{ Router::new().nest(\"/v1\", sub()) }}\n\
                 fn sub() -> Router {{ {inner} }}"
            )),
            [(some("/v1"), some("router"))]
        );
        for content in [
            // Called here, in an inline module, a method, wrapped, a test.
            format!("fn app() {{ serve(router()); }}\nfn router() -> Router {{ {inner} }}"),
            format!("mod api {{ pub fn router() -> Router {{ {inner} }} }}"),
            format!("impl App {{ fn router() -> Router {{ {inner} }} }}"),
            format!("fn router() -> Router {{ wrap({inner}) }}"),
            format!("#[test]\nfn router() -> Router {{ {inner} }}"),
            // Served where it is.
            format!("fn main() {{ let app = {inner}; serve(app); }}"),
        ] {
            let found = router(&content);
            assert_eq!(found, [(None, None)], "{content}");
        }
    }

    #[test]
    fn a_layer_on_a_method_router_is_part_of_the_routes_before_it() {
        let registered = |route: &str| -> Vec<Vec<String>> {
            extract_routes(&app(route), &[])
                .expect("extract")
                .into_iter()
                .map(|r| r.arguments)
                .collect()
        };
        let plain = registered(r#".route("/x", get(a).post(b))"#);
        assert_eq!(plain, [["get(a)"], ["post(b)"]]);
        assert_eq!(
            registered(r#".route("/x", get(a).post(b).layer(l))"#),
            [["get(a)", "layer(l)"], ["post(b)", "layer(l)"]]
        );
        assert_eq!(
            registered(r#".route("/x", get(a).layer(l).post(b))"#),
            [vec!["get(a)", "layer(l)"], vec!["post(b)"]]
        );
    }
}
