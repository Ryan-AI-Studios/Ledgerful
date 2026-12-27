use crate::index::routes::ExtractedRoute;
use crate::index::symbols::Symbol;
use crate::index::syntax_tree::Surroundings;
use miette::{IntoDiagnostic, Result};
use std::collections::{HashMap, HashSet};
use tree_sitter::{Node, Parser};

struct PendingRoute {
    route: ExtractedRoute,
    builder: Option<String>,
}

pub fn extract_routes(content: &str, _symbols: &[Symbol]) -> Result<Vec<ExtractedRoute>> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .into_diagnostic()?;

    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;
    let root = tree.root_node();

    let handler_info = collect_handler_info(root, content);
    let mut pending = Vec::new();

    collect_rust_routes(
        root,
        &mut Vec::new(),
        &Surroundings::of(root),
        content,
        &mut pending,
        &handler_info,
    );

    let nest_map = collect_nest_prefixes(root, content);
    let mut routes: Vec<ExtractedRoute> = pending
        .into_iter()
        .map(|mut p| {
            if let Some(ident) = p.builder.as_deref()
                && let Some(prefix) = nest_map.get(ident)
            {
                p.route.mount_prefix = Some(prefix.clone());
            }
            p.route
        })
        .collect();

    routes.sort_by(|a, b| {
        a.path_pattern
            .cmp(&b.path_pattern)
            .then_with(|| a.method.cmp(&b.method))
            .then_with(|| a.framework.cmp(&b.framework))
            .then_with(|| a.handler_name.cmp(&b.handler_name))
    });

    Ok(routes)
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
    routes: &mut Vec<PendingRoute>,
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
                && let Some(pending) = extract_decorator_route(
                    child.utf8_text(content.as_bytes()).unwrap_or(""),
                    &node,
                    above,
                    around,
                    content,
                    handler_info,
                )
            {
                routes.push(pending);
            }
        }

        // Check previous siblings (standard for outer attributes in many rust grammars)
        let mut prev = around.prev_sibling(node);
        while let Some(p) = prev {
            if p.kind() == "attribute_item" {
                // The route can stand above other attributes.
                if let Some(pending) = extract_decorator_route(
                    p.utf8_text(content.as_bytes()).unwrap_or(""),
                    &node,
                    above,
                    around,
                    content,
                    handler_info,
                ) {
                    routes.push(pending);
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

fn enclosing_let_ident(_node: Node, above: &[Node], content: &str) -> Option<String> {
    for n in above.iter().rev() {
        if n.kind() == "let_declaration"
            && let Some(pattern) = n.child_by_field_name("pattern")
        {
            return first_identifier(pattern, content);
        }
    }
    None
}

fn first_identifier(node: Node, content: &str) -> Option<String> {
    if node.kind() == "identifier" {
        let text = node.utf8_text(content.as_bytes()).unwrap_or("");
        if !text.is_empty() {
            return Some(text.to_string());
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(found) = first_identifier(child, content) {
            return Some(found);
        }
    }
    None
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

fn function_has_test_attrs(fn_node: Node, around: &Surroundings<'_>, content: &str) -> bool {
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

fn collect_nest_prefixes(root: Node, content: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "call_expression"
            && call_callee_name(node, content) == "nest"
            && let Some((prefix, idents)) = nest_prefix_and_idents(node, content)
        {
            for ident in idents {
                map.insert(ident, prefix.clone());
            }
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    map
}

fn nest_prefix_and_idents(call: Node, content: &str) -> Option<(String, HashSet<String>)> {
    let args = call.child_by_field_name("arguments")?;
    let mut prefix = None;
    let mut router_expr = None;
    let mut cursor = args.walk();
    for child in args.children(&mut cursor) {
        if child.kind() == "(" || child.kind() == ")" || child.kind() == "," {
            continue;
        }
        if prefix.is_none()
            && (child.kind() == "string_literal" || child.kind() == "raw_string_literal")
        {
            let text = child.utf8_text(content.as_bytes()).unwrap_or("");
            prefix = Some(text.trim_matches(|c| c == '"' || c == '#').to_string());
            continue;
        }
        if prefix.is_some() && router_expr.is_none() {
            router_expr = Some(child);
        }
    }
    let prefix = prefix?;
    let expr = router_expr?;
    let mut idents = HashSet::new();
    collect_router_idents(expr, content, &mut idents);
    Some((prefix, idents))
}

fn collect_router_idents(node: Node, content: &str, out: &mut HashSet<String>) {
    const SKIP: &[&str] = &[
        "Router",
        "new",
        "merge",
        "route",
        "layer",
        "route_layer",
        "nest",
        "nest_service",
        "get",
        "post",
        "put",
        "delete",
        "patch",
    ];
    if node.kind() == "identifier" {
        let text = node.utf8_text(content.as_bytes()).unwrap_or("");
        if !text.is_empty() && !SKIP.contains(&text) {
            out.insert(text.to_string());
        }
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_router_idents(child, content, out);
    }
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

fn extract_axum_route(
    call_node: &Node,
    above: &[Node],
    around: &Surroundings<'_>,
    content: &str,
    routes: &mut Vec<PendingRoute>,
    handler_info: &std::collections::HashMap<String, HandlerInfo>,
) {
    let args_node = match call_node.child_by_field_name("arguments") {
        Some(node) => node,
        None => return,
    };
    let mut arg_cursor = args_node.walk();
    let args: Vec<Node> = args_node.children(&mut arg_cursor).collect();

    if args.len() < 2 {
        return;
    }

    let path = match args.get(1) {
        Some(t) => {
            let t = t.utf8_text(content.as_bytes()).unwrap_or("");
            t.trim_matches('"').to_string()
        }
        None => return,
    };

    let builder = enclosing_let_ident(*call_node, above, content);
    let router_has_auth = builder_layer_is_secured(*call_node, above, content);
    let route_source = if enclosing_function_is_test(*call_node, above, around, content) {
        "TEST"
    } else {
        "BUILDER"
    };

    for arg in args {
        if arg.kind() == "call_expression" {
            let text = arg.utf8_text(content.as_bytes()).unwrap_or("");
            for &method in HTTP_METHODS {
                if text.starts_with(method) || text.contains(&format!("::{}", method)) {
                    let (handler, evidence_suffix) = find_axum_handler_kind(&arg, content);
                    let info = handler_info.get(&handler);

                    let mut auth = Vec::new();
                    if router_has_auth {
                        auth.push("secured".to_string());
                    }
                    if let Some(i) = info
                        && i.is_secured
                        && !auth.contains(&"secured".to_string())
                    {
                        auth.push("secured".to_string());
                    }
                    let auth_reqs = if auth.is_empty() { None } else { Some(auth) };
                    let schemas = info.map(|i| i.schemas.clone());

                    routes.push(PendingRoute {
                        route: ExtractedRoute {
                            method: method.to_uppercase(),
                            path_pattern: path.clone(),
                            handler_name: handler.clone(),
                            framework: "Axum".to_string(),
                            route_source: route_source.to_string(),
                            mount_prefix: None,
                            is_dynamic: path.contains(':') || path.contains('*'),
                            route_confidence: 0.9,
                            evidence: format!("{}({}){}", method, path, evidence_suffix),
                            auth_requirements: auth_reqs,
                            schema_refs: schemas,
                            owning_service: None,
                            consumers: None,
                            arguments: vec![text.to_string()],
                            router_calls: router_calls(*call_node, above, content),
                        },
                        builder: builder.clone(),
                    });
                }
            }
        }
    }
}

fn find_axum_handler_kind(node: &Node, content: &str) -> (String, String) {
    if let Some(args_node) = node.child_by_field_name("arguments") {
        let mut arg_cursor = args_node.walk();
        for arg in args_node.children(&mut arg_cursor) {
            if arg.kind() == "(" || arg.kind() == ")" || arg.kind() == "," {
                continue;
            }
            if arg.kind() == "closure_expression" {
                return ("unknown".to_string(), " -> <closure>".to_string());
            }
            if arg.kind() == "identifier" || arg.kind() == "scoped_identifier" {
                let text = arg.utf8_text(content.as_bytes()).unwrap_or("");
                // Final segment only — collect_handler_info keys by bare name.
                let name = text.split("::").last().unwrap_or(text).to_string();
                return (name.clone(), format!(" -> {name}"));
            }
            if arg.kind() != "line_comment" && arg.kind() != "block_comment" {
                return ("unknown".to_string(), " -> <not_identifier>".to_string());
            }
        }
    }
    ("unknown".to_string(), " -> unknown".to_string())
}

fn extract_decorator_route(
    attr_text: &str,
    fn_node: &Node,
    above: &[Node],
    around: &Surroundings<'_>,
    content: &str,
    handler_info: &std::collections::HashMap<String, HandlerInfo>,
) -> Option<PendingRoute> {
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

            return Some(PendingRoute {
                route: ExtractedRoute {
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
                },
                builder: enclosing_let_ident(*fn_node, above, content),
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
}
