use tree_sitter::Node;

/// Whether a node of this kind is a function, with a body of its own.
pub(super) fn is_function(kind: &str) -> bool {
    matches!(
        kind,
        "function_declaration"
            | "function_expression"
            | "generator_function"
            | "generator_function_declaration"
            | "arrow_function"
            | "method_definition"
    )
}

/// Whether a node only stands around an expression: `(f)`, `f as T`, `await f`.
pub(super) fn is_wrapper(kind: &str) -> bool {
    matches!(
        kind,
        "parenthesized_expression"
            | "as_expression"
            | "type_assertion"
            | "non_null_expression"
            | "satisfies_expression"
            | "await_expression"
            | "ts_non_null_expression"
    )
}

/// The arrow function, function expression or generator function expression
/// that `value` is, also inside wrappers.
pub(crate) fn function_value(mut value: Node<'_>) -> Option<Node<'_>> {
    loop {
        if matches!(
            value.kind(),
            "arrow_function" | "function_expression" | "generator_function"
        ) {
            return Some(value);
        }
        if !is_wrapper(value.kind()) {
            return None;
        }
        let mut cursor = value.walk();
        let inner = value.named_children(&mut cursor).find(|child| {
            !child.is_extra() && !matches!(child.kind(), "type_annotation" | "type_arguments")
        });
        value = inner?;
    }
}

/// The function that a script gives out as itself (0814): the value of the last
/// `module.exports = ..` outside any function that is a function, also in a
/// chain such as `module.exports = exports = function () {}`. None when another
/// value replaces it for sure, as a later `module.exports = {}` does.
pub(crate) fn module_function<'t>(root: Node<'t>, content: &str) -> Option<Node<'t>> {
    if !content.contains("module.exports") {
        return None;
    }
    let mut found = None;
    let mut cursor = root.walk();
    // Without recursion, in the order of the text.
    let mut nodes = vec![root];
    while let Some(node) = nodes.pop() {
        let kind = node.kind();
        if is_function(kind)
            || matches!(
                kind,
                "class" | "class_declaration" | "abstract_class_declaration"
            )
        {
            continue;
        }
        if kind == "assignment_expression" {
            let (mut value, mut whole) = (node, false);
            while value.kind() == "assignment_expression"
                && let Some(left) = value.child_by_field_name("left")
                && let Some(right) = value.child_by_field_name("right")
            {
                whole |= left.utf8_text(content.as_bytes()) == Ok("module.exports");
                value = right;
            }
            if whole {
                let function = function_value(value);
                // `Object.assign(module.exports, ..)` is the same function.
                let again = || {
                    let text = value.utf8_text(content.as_bytes());
                    text.is_ok_and(|text| text.contains("module.exports"))
                };
                if function.is_some() || (surely_runs(node) && !again()) {
                    found = function;
                }
            }
            // The rest of the chain is read.
            if value.kind() != "assignment_expression" {
                nodes.push(value);
                continue;
            }
        }
        let first = nodes.len();
        nodes.extend(node.children(&mut cursor));
        nodes[first..].reverse();
    }
    found
}

/// Whether the expression is in no branch of the file, by the rules of
/// `module_exports`.
fn surely_runs(expression: Node<'_>) -> bool {
    let mut node = expression;
    while let Some(parent) = node.parent() {
        let runs = match parent.kind() {
            "program" => return true,
            "try_statement" => node.kind() == "finally_clause",
            kind => matches!(
                kind,
                "expression_statement"
                    | "parenthesized_expression"
                    | "sequence_expression"
                    | "variable_declarator"
                    | "variable_declaration"
                    | "lexical_declaration"
                    | "statement_block"
                    | "labeled_statement"
                    | "finally_clause"
            ),
        };
        if !runs {
            return false;
        }
        node = parent;
    }
    false
}

/// The name that `exports.name` or `module.exports.name` gives, as the target of
/// an assignment (0802).
pub(crate) fn exported_name<'c>(target: Node, content: &'c str) -> Option<&'c str> {
    if target.kind() != "member_expression" {
        return None;
    }
    let object = target.child_by_field_name("object")?;
    let object = object.utf8_text(content.as_bytes()).ok()?;
    let property = target.child_by_field_name("property")?;
    if !matches!(object, "exports" | "module.exports") || property.kind() != "property_identifier" {
        return None;
    }
    property.utf8_text(content.as_bytes()).ok()
}

/// The arrow function, function expression or generator function expression that
/// `host` gives a name, and that name (0802): a variable, a class field, `export
/// default` or `exports.name`.
pub(crate) fn hosted_function<'t, 'c>(
    host: Node<'t>,
    content: &'c str,
) -> Option<(Node<'t>, &'c str)> {
    let named = |kind: &str| -> Option<&'c str> {
        let name = host.child_by_field_name("name")?;
        let text = name.utf8_text(content.as_bytes()).ok();
        text.filter(|_| name.kind() == kind)
    };
    let (name, field) = match host.kind() {
        "variable_declarator" => (named("identifier")?, "value"),
        "public_field_definition" => (named("property_identifier")?, "value"),
        "export_statement" => ("default", "value"),
        "assignment_expression" => {
            let target = host.child_by_field_name("left")?;
            (exported_name(target, content)?, "right")
        }
        _ => return None,
    };
    function_value(host.child_by_field_name(field)?).map(|function| (function, name))
}

/// Extract the method name from a member_expression (e.g. obj.method -> "method").
/// Used by routes/observability which need the bare method name.
pub fn extract_ts_member_name(node: Node, content: &str) -> String {
    let mut cursor = node.walk();
    let mut last_ident = String::new();
    for child in node.children(&mut cursor) {
        if child.kind() == "property_identifier" || child.kind() == "identifier" {
            last_ident = child
                .utf8_text(content.as_bytes())
                .unwrap_or("")
                .to_string();
        }
    }
    last_ident
}

/// Extract a dotted `receiver.field` form from a TS member_expression.
///
/// Mirrors Go's cross-package callee shape so external members like
/// `axios.get` are not collapsed to bare `get` (0089 Part B / DoD-9).
pub fn extract_ts_member_qualified(node: Node, content: &str) -> String {
    let text = node.utf8_text(content.as_bytes()).unwrap_or("").trim();
    if text.is_empty() {
        return String::new();
    }
    // Simple identifier paths (no optional chaining / computed members).
    if text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '$')
    {
        return text.to_string();
    }
    let obj = extract_ts_object_name(node, content);
    let field = extract_ts_member_name(node, content);
    if obj.is_empty() {
        field
    } else if field.is_empty() {
        obj
    } else {
        format!("{obj}.{field}")
    }
}

/// Extract the object name from a member_expression (e.g. app.get -> "app").
pub fn extract_ts_object_name(node: Node, content: &str) -> String {
    let mut cursor = node.walk();
    // The first child is typically the object
    for child in node.children(&mut cursor) {
        if child.kind() == "identifier" || child.kind() == "member_expression" {
            // For simple identifiers, return the name.
            // For nested member expressions (e.g. this.app), take the last identifier.
            if child.kind() == "identifier" {
                return child
                    .utf8_text(content.as_bytes())
                    .unwrap_or("")
                    .to_string();
            }
        }
    }
    String::new()
}
