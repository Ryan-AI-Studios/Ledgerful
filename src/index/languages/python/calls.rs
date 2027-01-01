use super::self_calls::SelfClasses;
use crate::index::call_graph::{
    ABOVE_EVIDENCE, CallEdge, CallKind, EXPRESSION_EVIDENCE, INIT_BASE_EVIDENCE, INIT_EVIDENCE,
    MADE_EVIDENCE, ResolutionStatus, VALUE_EVIDENCE,
};
use crate::index::module_exports::constructors::{PythonClasses, python_bases, python_classes};
use crate::index::symbols::Symbol;
use miette::{IntoDiagnostic, Result};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tree_sitter::Parser;

pub fn extract_calls(path: &Path, content: &str, _symbols: &[Symbol]) -> Result<Vec<CallEdge>> {
    let mut parser = Parser::new();
    let language = tree_sitter_python::LANGUAGE;
    parser.set_language(&language.into()).into_diagnostic()?;

    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;

    let mut edges = Vec::new();
    let mut scopes = Scopes::new(content);
    let root = tree.root_node();
    scopes.modules = imported_anywhere(root, content);
    if content.contains("class") {
        scopes.classes = python_classes(root, content);
        scopes.selves = SelfClasses::read(root, content, &scopes.modules, &scopes.classes);
    }
    let above = &mut Vec::new();
    collect_py_call_edges(path, root, above, content, &mut scopes, &mut edges);
    // After all calls: a call is enough where a function also names its target.
    collect_py_value_edges(path, root, above, content, &mut scopes, &mut edges);
    Ok(edges)
}

/// `above` holds the nodes above `node`, the root first; see
/// [`crate::index::syntax_tree::Surroundings`] for why the walk carries them.
fn collect_py_call_edges<'t>(
    path: &Path,
    node: tree_sitter::Node<'t>,
    above: &mut Vec<tree_sitter::Node<'t>>,
    content: &str,
    scopes: &mut Scopes,
    edges: &mut Vec<CallEdge>,
) {
    let kind = node.kind();

    if kind == "call" {
        let caller_name = find_py_enclosing_function(node, above, content);
        // In Python tree-sitter, a call node's first child is the function being called.
        let callee_node = node.child(0);
        if let Some(callee) = callee_node {
            match callee.kind() {
                "identifier" => {
                    let name = callee
                        .utf8_text(content.as_bytes())
                        .unwrap_or("")
                        .to_string();
                    if !name.is_empty() {
                        // Check if this is a known dynamic-dispatch pattern like getattr()
                        // A parameter or local variable of the name is a
                        // value: the call is never linked.
                        let call_kind =
                            if name == "getattr" || bound_by_value(node, above, &name, scopes) {
                                CallKind::Dynamic
                            } else {
                                CallKind::Direct
                            };
                        let resolution_status = if call_kind == CallKind::Dynamic {
                            ResolutionStatus::Unresolved
                        } else {
                            ResolutionStatus::Resolved
                        };
                        let confidence = call_kind.default_confidence();
                        let mut evidence = format!("call_expr:{name}()");
                        // `Kit()` of a class of the file (0822).
                        if call_kind == CallKind::Direct
                            && let Some(mark) = constructed_mark(&name, scopes)
                        {
                            evidence.push_str(&mark);
                        }
                        edges.push(CallEdge {
                            caller_name,
                            caller_file: path.to_path_buf(),
                            callee_name: name,
                            callee_file: None,
                            call_kind,
                            resolution_status,
                            confidence,
                            evidence,
                            self_type: None,
                            args: None,
                            at: Some(node.start_byte()),
                        });
                    }
                }
                "attribute" => {
                    // e.g. obj.method() / json.loads() — store dotted receiver.field
                    // so external members do not false-resolve to bare local names.
                    let callee_name =
                        super::common::extract_py_attribute_qualified(callee, content);
                    if !callee_name.is_empty() {
                        let full_text =
                            node.utf8_text(content.as_bytes()).unwrap_or("").to_string();
                        let mut evidence = format!("method_call:{full_text}");
                        let built = (callee_name == "__init__")
                            .then(|| super_mark(callee, above, content, scopes))
                            .flatten();
                        if let Some(mark) =
                            built.or_else(|| self_mark(node, callee, above, content, scopes))
                        {
                            evidence.push_str(&mark);
                        } else if !callee_name.contains('.') && on_expression(callee, content) {
                            evidence.push_str(EXPRESSION_EVIDENCE);
                        }
                        edges.push(CallEdge {
                            caller_name,
                            caller_file: path.to_path_buf(),
                            callee_name,
                            callee_file: None,
                            call_kind: CallKind::MethodCall,
                            resolution_status: ResolutionStatus::Resolved,
                            confidence: CallKind::MethodCall.default_confidence(),
                            evidence,
                            self_type: None,
                            args: None,
                            at: Some(node.start_byte()),
                        });
                    }
                }
                _ => {
                    // Unrecognized pattern (e.g. subscript, lambda invocation)
                    let text = callee
                        .utf8_text(content.as_bytes())
                        .unwrap_or("")
                        .to_string();
                    if !text.is_empty() {
                        let evidence = format!("dynamic:{text}");
                        edges.push(CallEdge {
                            caller_name,
                            caller_file: path.to_path_buf(),
                            callee_name: text,
                            callee_file: None,
                            call_kind: CallKind::Dynamic,
                            resolution_status: ResolutionStatus::Unresolved,
                            confidence: CallKind::Dynamic.default_confidence(),
                            evidence,
                            self_type: None,
                            args: None,
                            at: Some(node.start_byte()),
                        });
                    }
                }
            }
        }
    }

    // Recurse into children
    above.push(node);
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_py_call_edges(path, child, above, content, scopes, edges);
    }
    above.pop();
}

/// The names that stand as a value in a function, such as `parse` of
/// `map(parse, rows)` (0797). Which of them are functions is for the resolver.
fn collect_py_value_edges<'t>(
    path: &Path,
    node: tree_sitter::Node<'t>,
    above: &mut Vec<tree_sitter::Node<'t>>,
    content: &str,
    scopes: &mut Scopes,
    edges: &mut Vec<CallEdge>,
) {
    // In an annotation `A | B` reads like an operator.
    if node.kind() == "type" {
        return;
    }
    // `lib.work` of an imported `lib` (0803); whether `lib` is the module where
    // it stands is for the resolver.
    let name = match node.kind() {
        "identifier" if is_value_position(node, above) => node
            .utf8_text(content.as_bytes())
            .ok()
            .filter(|name| !bound_by_value(node, above, name, scopes)),
        "attribute" if is_value_position(node, above) => node
            .utf8_text(content.as_bytes())
            .ok()
            .filter(|path| is_path_of(path, &scopes.modules)),
        _ => None,
    };
    // `self.name` that is handed on uses the method (0823). Without a mark it
    // says nothing, and neither does `super()` without a sure method.
    let own = (node.kind() == "attribute" && is_value_position(node, above))
        .then(|| self_mark(node, node, above, content, scopes))
        .flatten()
        .filter(|mark| mark != ABOVE_EVIDENCE);
    let used = match own {
        Some(mark) => node.utf8_text(content.as_bytes()).ok().map(|text| {
            let callee = super::common::extract_py_attribute_qualified(node, content);
            (callee, format!("{VALUE_EVIDENCE}{text}{mark}"))
        }),
        None => name.map(|name| (name.to_string(), format!("{VALUE_EVIDENCE}{name}"))),
    };
    if let Some((callee_name, evidence)) = used {
        edges.push(CallEdge {
            caller_name: find_py_enclosing_function(node, above, content),
            caller_file: path.to_path_buf(),
            callee_name,
            callee_file: None,
            call_kind: CallKind::Direct,
            resolution_status: ResolutionStatus::Resolved,
            confidence: CallKind::Direct.default_confidence(),
            evidence,
            self_type: None,
            args: None,
            at: Some(node.start_byte()),
        });
    }

    above.push(node);
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_py_value_edges(path, child, above, content, scopes, edges);
    }
    above.pop();
}

/// The classes of a parsed file with their methods (0823, 0845).
pub(crate) fn self_classes<'c>(
    root: tree_sitter::Node,
    content: &'c str,
    classes: &PythonClasses<'c>,
) -> SelfClasses<'c> {
    SelfClasses::read(root, content, &imported_anywhere(root, content), classes)
}

/// The same for a file that is not parsed yet; `None` when it cannot be.
pub(crate) fn read_self_classes(content: &str) -> Option<SelfClasses<'_>> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .ok()?;
    let tree = crate::index::syntax_tree::parse(&mut parser, content).ok()?;
    let root = tree.root_node();
    Some(self_classes(root, content, &python_classes(root, content)))
}

/// The names that an import anywhere in the file binds.
fn imported_anywhere<'c>(root: tree_sitter::Node, content: &'c str) -> HashSet<&'c str> {
    let mut names = HashSet::new();
    let mut nodes = vec![root];
    let mut cursor = root.walk();
    while let Some(node) = nodes.pop() {
        match node.kind() {
            "import_statement" | "import_from_statement" => {
                names.extend(imported_names(node, content));
            }
            _ => nodes.extend(node.named_children(&mut cursor)),
        }
    }
    names
}

/// Whether `path` is names with dots, the first of them one of `modules`.
fn is_path_of(path: &str, modules: &HashSet<&str>) -> bool {
    path.split_once('.')
        .is_some_and(|(first, _)| modules.contains(first))
        && path
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
}

/// Whether the expression `node` is handed on: an argument, an item, what is
/// assigned or returned, an operand, a decorator. A place that is not listed,
/// such as a pattern or a base class, is not one.
fn is_value_position<'t>(mut node: tree_sitter::Node<'t>, above: &[tree_sitter::Node<'t>]) -> bool {
    for (at, &parent) in above.iter().enumerate().rev() {
        let is = |field: &str| parent.child_by_field_name(field) == Some(node);
        match parent.kind() {
            // `(f)`, `await f` and `return a, b` stand where the whole stands.
            "parenthesized_expression" | "await" | "expression_list" => {}
            "argument_list" => {
                return above[..at]
                    .last()
                    .is_none_or(|p| p.kind() != "class_definition");
            }
            "list"
            | "tuple"
            | "set"
            | "return_statement"
            | "yield"
            | "boolean_operator"
            | "binary_operator"
            | "comparison_operator"
            // `@cached`; `@cached()` is a call.
            | "decorator" => return true,
            "keyword_argument"
            | "default_parameter"
            | "typed_default_parameter"
            | "named_expression"
            | "pair" => return is("value"),
            "assignment" | "augmented_assignment" => return is("right"),
            "lambda" | "list_comprehension" | "set_comprehension" | "generator_expression" => {
                return is("body");
            }
            // `a if condition else b`
            "conditional_expression" => {
                let mut cursor = parent.walk();
                let condition = parent
                    .named_children(&mut cursor)
                    .filter(|c| !c.is_extra())
                    .nth(1);
                return condition != Some(node);
            }
            _ => return false,
        }
        node = parent;
    }
    false
}

/// What a scope says of one name.
#[derive(Debug, Default, Clone, Copy)]
struct Scope {
    global: bool,
    nonlocal: bool,
    function: bool,
    value: bool,
    parameter: bool,
    /// `from .. import name` in the function.
    imported: bool,
}

/// What each scope of a file says of its names, read when first asked: reading a
/// long body again for every name is slow.
struct Scopes<'c> {
    content: &'c str,
    /// By the id of the function, lambda, loop or comprehension.
    read: HashMap<usize, HashMap<&'c str, Scope>>,
    /// See [`module_bindings`].
    module: Option<HashMap<&'c str, Vec<(usize, usize)>>>,
    /// See [`imported_anywhere`].
    modules: HashSet<&'c str>,
    /// The classes of the file, for their construction (0822).
    classes: PythonClasses<'c>,
    /// The classes of the file with their methods (0823).
    selves: SelfClasses<'c>,
}

impl<'c> Scopes<'c> {
    fn new(content: &'c str) -> Self {
        Self {
            content,
            read: HashMap::new(),
            module: None,
            modules: HashSet::new(),
            classes: PythonClasses::default(),
            selves: SelfClasses::default(),
        }
    }

    /// Whether code outside any function has bound `name` by the byte `at`.
    fn rebound(&mut self, module: tree_sitter::Node, name: &str, at: usize) -> bool {
        let content = self.content;
        let Some(ranges) = self
            .module
            .get_or_insert_with(|| module_bindings(module, content))
            .get(name)
        else {
            return false;
        };
        let after = ranges.partition_point(|range| range.0 <= at);
        ranges[..after].last().is_some_and(|range| at < range.1)
    }

    fn of(&mut self, node: tree_sitter::Node, name: &str) -> Scope {
        let content = self.content;
        self.read
            .entry(node.id())
            .or_insert_with(|| read_scope(node, content))
            .get(name)
            .copied()
            .unwrap_or_default()
    }
}

fn read_scope<'c>(node: tree_sitter::Node, content: &'c str) -> HashMap<&'c str, Scope> {
    let mut read: HashMap<&'c str, Scope> = HashMap::new();
    match node.kind() {
        "function_definition" | "lambda" => {
            if let Some(body) = node.child_by_field_name("body") {
                read_body(body, content, &mut read);
            }
            if let Some(parameters) = node.child_by_field_name("parameters") {
                for name in parameter_names(parameters, content) {
                    read.entry(name).or_default().parameter = true;
                }
            }
        }
        "for_statement" => {
            let mut names = Vec::new();
            if let Some(left) = node.child_by_field_name("left") {
                target_names(left, content, &mut names);
            }
            for name in names {
                read.entry(name).or_default().value = true;
            }
        }
        // The `as name` of these holds in their own block, also outside a
        // function.
        "with_statement" | "except_clause" => {
            for name in as_names(node, content) {
                read.entry(name).or_default().value = true;
            }
        }
        // A comprehension.
        _ => {
            let mut names = Vec::new();
            let mut cursor = node.walk();
            for clause in node.named_children(&mut cursor) {
                if clause.kind() == "for_in_clause"
                    && let Some(left) = clause.child_by_field_name("left")
                {
                    target_names(left, content, &mut names);
                }
            }
            for name in names {
                read.entry(name).or_default().value = true;
            }
        }
    }
    read
}

/// Whether an enclosing function, lambda or comprehension binds `name` as a
/// value.
fn bound_by_value(
    call: tree_sitter::Node,
    above: &[tree_sitter::Node],
    name: &str,
    scopes: &mut Scopes,
) -> bool {
    let mut child = call;
    let mut in_function = false;
    for &node in above.iter().rev() {
        match node.kind() {
            "with_statement" | "except_clause"
                if child.kind() == "block" && scopes.of(node, name).value =>
            {
                return true;
            }
            // Python runs a module from top to bottom.
            "module" if !in_function => return scopes.rebound(node, name, call.start_byte()),
            // Outside a function too, where nothing else says what a loop binds.
            "for_statement"
                if node.child_by_field_name("body") == Some(child)
                    && scopes.of(node, name).value =>
            {
                return true;
            }
            "function_definition" | "lambda" if node.child_by_field_name("body") == Some(child) => {
                let scope = scopes.of(node, name);
                // `global` names the module's, and a `def` is a function.
                if scope.global || scope.function {
                    return false;
                }
                if (scope.value && !scope.nonlocal) || scope.parameter {
                    return true;
                }
                // The import says which function it is, see `call_graph::Sight`.
                if scope.imported {
                    return false;
                }
            }
            "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression"
                if scopes.of(node, name).value =>
            {
                return true;
            }
            _ => {}
        }
        in_function |= matches!(node.kind(), "function_definition" | "lambda");
        child = node;
    }
    false
}

/// The names after `as` of a `with` statement or an `except` clause.
pub(crate) fn as_names<'c>(node: tree_sitter::Node, content: &'c str) -> Vec<&'c str> {
    let mut targets = Vec::new();
    targets.extend(node.child_by_field_name("alias"));
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "as_pattern" => targets.extend(child.child_by_field_name("alias")),
            "with_clause" => {
                let mut items = child.walk();
                for item in child.named_children(&mut items) {
                    if let Some(value) = item.child_by_field_name("value")
                        && value.kind() == "as_pattern"
                    {
                        targets.extend(value.child_by_field_name("alias"));
                    }
                }
            }
            _ => {}
        }
    }
    let mut names = Vec::new();
    for target in targets {
        target_names(target, content, &mut names);
    }
    names
}

/// The mark of `name()` when it constructs a class of the file (0822), with the
/// class itself when the file has no constructor for it (0899).
fn constructed_mark(name: &str, scopes: &Scopes) -> Option<String> {
    let classes = &scopes.classes;
    let init = match classes.has(name) {
        true => classes.constructed_by(name),
        false => None,
    };
    let base = match init {
        Some(Ok((class, method))) => return Some(format!("{INIT_EVIDENCE}{class}.{method}")),
        Some(Err(base)) => format!("{INIT_BASE_EVIDENCE}{base}"),
        None => String::new(),
    };
    let made = match classes.makes_itself(name) {
        true => format!("{MADE_EVIDENCE}{name}"),
        false => String::new(),
    };
    Some(format!("{made}{base}")).filter(|mark| !mark.is_empty())
}

/// The mark of `super().__init__` or `super(Kit, self).__init__` in a method of
/// a class with one base (0822).
fn super_mark(
    callee: tree_sitter::Node,
    above: &[tree_sitter::Node],
    content: &str,
    scopes: &Scopes,
) -> Option<String> {
    let text = |node: tree_sitter::Node| node.utf8_text(content.as_bytes()).unwrap_or_default();
    let object = callee.child_by_field_name("object")?;
    let function = object.child_by_field_name("function")?;
    if object.kind() != "call" || text(function) != "super" {
        return None;
    }
    let method = above
        .iter()
        .rposition(|node| node.kind() == "function_definition")?;
    // The method stands in the body of the class, perhaps decorated.
    let class = above[..method]
        .iter()
        .rev()
        .find(|node| !matches!(node.kind(), "block" | "decorated_definition"))?;
    if class.kind() != "class_definition" {
        return None;
    }
    let arguments = object.child_by_field_name("arguments")?;
    if let Some(first) = arguments.named_child(0)
        && class.child_by_field_name("name").map(text) != Some(text(first))
    {
        return None;
    }
    let (bases, _) = python_bases(*class, content);
    let [base] = bases.as_slice() else {
        return None;
    };
    Some(match scopes.classes.init_of(base)? {
        Ok(class) => format!("{INIT_EVIDENCE}{class}.__init__"),
        Err(base) => format!("{INIT_BASE_EVIDENCE}{base}"),
    })
}

/// Whether the object of the attribute `member` is a call or a literal, also
/// in brackets or behind `await`, whose method only the class can say (0908).
/// `yield` is one too, as its value is not known. Not `super()`, which has its
/// own rules.
fn on_expression(member: tree_sitter::Node, content: &str) -> bool {
    let Some(mut object) = member.child_by_field_name("object") else {
        return false;
    };
    while matches!(
        object.kind(),
        "parenthesized_expression" | "await" | "named_expression" | "unary_operator"
    ) {
        let inner = match object.kind() {
            // `(m := make())` and `(-1)`
            "named_expression" => object.child_by_field_name("value"),
            "unary_operator" => object.child_by_field_name("argument"),
            _ => {
                let mut cursor = object.walk();
                object.named_children(&mut cursor).find(|c| !c.is_extra())
            }
        };
        let Some(inner) = inner else {
            return false;
        };
        object = inner;
    }
    match object.kind() {
        "call" => object
            .child_by_field_name("function")
            .is_none_or(|function| function.utf8_text(content.as_bytes()) != Ok("super")),
        "string"
        | "concatenated_string"
        | "integer"
        | "float"
        | "list"
        | "dictionary"
        | "set"
        | "tuple"
        | "list_comprehension"
        | "set_comprehension"
        | "dictionary_comprehension"
        | "generator_expression"
        | "yield" => true,
        _ => false,
    }
}

/// The mark of `self.name`, `cls.name` or `super().name` (0823), the attribute
/// `member`. Every one on `super()` gets one: it is never linked by its name
/// alone. `at` is the call of it, or `member` itself, and `above` holds the nodes
/// above `at`.
fn self_mark(
    at: tree_sitter::Node,
    member: tree_sitter::Node,
    above: &[tree_sitter::Node],
    content: &str,
    scopes: &mut Scopes,
) -> Option<String> {
    let text = |node: tree_sitter::Node| node.utf8_text(content.as_bytes()).unwrap_or_default();
    let object = member.child_by_field_name("object")?;
    let name = text(member.child_by_field_name("attribute")?);
    match object.kind() {
        // Without a method there is nothing to look for.
        "identifier" if scopes.selves.has_methods() => {
            let class = class_of_object(at, above, text(object), scopes)?;
            scopes.selves.self_mark(class, name)
        }
        "call" if object.child_by_field_name("function").map(text) == Some("super") => {
            let arguments = object.child_by_field_name("arguments")?;
            let mut cursor = arguments.walk();
            let given: Vec<_> = arguments.named_children(&mut cursor).collect();
            let class = match given.as_slice() {
                [] => class_of_method(at, above, scopes),
                // `super(Kit, self)` of the class around the code.
                [kit, own] => class_of_object(at, above, text(*own), scopes)
                    .filter(|&class| scopes.selves.name(class) == Some(text(*kit))),
                _ => None,
            };
            let mark = class.and_then(|class| scopes.selves.mark(class, name, true));
            Some(mark.unwrap_or_else(|| ABOVE_EVIDENCE.to_string()))
        }
        _ => None,
    }
}

/// The class of the method whose body `call` stands in itself, which `super()`
/// without arguments needs.
fn class_of_method(
    call: tree_sitter::Node,
    above: &[tree_sitter::Node],
    scopes: &Scopes,
) -> Option<usize> {
    let mut child = call;
    for &node in above.iter().rev() {
        match node.kind() {
            "function_definition" if node.child_by_field_name("body") == Some(child) => {
                let method = scopes.selves.method(node.id())?;
                return method.receiver.map(|_| method.class);
            }
            "lambda"
            | "class_definition"
            | "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression" => return None,
            _ => {}
        }
        child = node;
    }
    None
}

/// The class whose object or class `name` is where `call` stands: the first
/// parameter of a method around it that nothing in between binds again.
fn class_of_object(
    call: tree_sitter::Node,
    above: &[tree_sitter::Node],
    name: &str,
    scopes: &mut Scopes,
) -> Option<usize> {
    let mut child = call;
    for &node in above.iter().rev() {
        let body = node.child_by_field_name("body") == Some(child);
        match node.kind() {
            "function_definition" if body => {
                let scope = scopes.of(node, name);
                if scope.value || scope.function || scope.imported || scope.global {
                    return None;
                }
                if let Some(method) = scopes.selves.method(node.id()) {
                    return (method.receiver == Some(name)).then_some(method.class);
                }
                if scope.parameter {
                    return None;
                }
            }
            "lambda" if body => {
                let scope = scopes.of(node, name);
                if scope.parameter || scope.value {
                    return None;
                }
            }
            "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression"
                if scopes.of(node, name).value =>
            {
                return None;
            }
            // Its body does not see the names of the method around it.
            "class_definition" => return None,
            _ => {}
        }
        child = node;
    }
    None
}

/// The names that an `import` or `from .. import` statement binds.
pub(crate) fn imported_names<'c>(node: tree_sitter::Node, content: &'c str) -> Vec<&'c str> {
    let mut cursor = node.walk();
    node.children_by_field_name("name", &mut cursor)
        .filter_map(|name| {
            let bound = match name.child_by_field_name("alias") {
                Some(alias) => alias,
                // `import a.b` binds `a`.
                None if node.kind() == "import_statement" => name.named_child(0)?,
                None => name,
            };
            bound.utf8_text(content.as_bytes()).ok()
        })
        .collect()
}

/// Add the names that a pattern of `case` captures. A name with a dot, the
/// class of `Point(..)` and the keyword of `a=name` are none.
pub(crate) fn capture_names<'c>(
    node: tree_sitter::Node,
    content: &'c str,
    names: &mut Vec<&'c str>,
) {
    let skipped = match node.kind() {
        "dotted_name" => {
            if node.named_child_count() == 1 {
                names.extend(node.utf8_text(content.as_bytes()).ok());
            }
            return;
        }
        "identifier" => {
            names.extend(node.utf8_text(content.as_bytes()).ok());
            return;
        }
        "class_pattern" | "keyword_pattern" => 1,
        "case_pattern" | "as_pattern" | "splat_pattern" | "list_pattern" | "tuple_pattern"
        | "union_pattern" | "dict_pattern" => 0,
        _ => return,
    };
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor).skip(skipped) {
        capture_names(child, content, names);
    }
}

/// Where code outside any function binds a name that no `def` or `class` of the
/// module has: from the byte after the statement, or from the block of a `with`,
/// to the next import of the name. Only a statement that always runs counts,
/// and no `name = m.f`, which says which function it is (0799).
fn module_bindings<'c>(
    module: tree_sitter::Node,
    content: &'c str,
) -> HashMap<&'c str, Vec<(usize, usize)>> {
    let mut defined = HashSet::new();
    let mut bound: Vec<(&'c str, usize)> = Vec::new();
    let mut cursor = module.walk();
    for statement in module.named_children(&mut cursor) {
        match statement.kind() {
            "expression_statement" => {
                let mut cursor = statement.walk();
                for expression in statement.named_children(&mut cursor) {
                    let end = statement.end_byte();
                    for name in assigned_names(expression, content) {
                        bound.push((name, end));
                    }
                }
            }
            "for_statement" => {
                if let Some(left) = statement.child_by_field_name("left") {
                    let mut names = Vec::new();
                    target_names(left, content, &mut names);
                    bound.extend(names.into_iter().map(|name| (name, statement.end_byte())));
                }
            }
            "with_statement" => {
                if let Some(body) = statement.child_by_field_name("body") {
                    let names = as_names(statement, content);
                    bound.extend(names.into_iter().map(|name| (name, body.start_byte())));
                }
            }
            _ => {}
        }
    }

    // In the order of the text.
    let mut imports: HashMap<&'c str, Vec<usize>> = HashMap::new();
    let mut nodes = vec![module];
    let mut cursor = module.walk();
    while let Some(node) = nodes.pop() {
        match node.kind() {
            "import_statement" | "import_from_statement" => {
                for name in imported_names(node, content) {
                    imports.entry(name).or_default().push(node.start_byte());
                }
            }
            // Also one under `if` or `try`.
            "function_definition" | "class_definition" => defined.extend(
                node.child_by_field_name("name")
                    .and_then(|name| name.utf8_text(content.as_bytes()).ok()),
            ),
            _ => nodes.extend(node.named_children(&mut cursor)),
        }
    }
    for starts in imports.values_mut() {
        starts.sort_unstable();
    }

    let mut ranges: HashMap<&'c str, Vec<(usize, usize)>> = HashMap::new();
    for (name, from) in bound {
        if defined.contains(name) {
            continue;
        }
        let of_name = ranges.entry(name).or_default();
        // Already bound there.
        if of_name.last().is_some_and(|range| from < range.1) {
            continue;
        }
        let until = imports
            .get(name)
            .and_then(|starts| starts.get(starts.partition_point(|&start| start < from)))
            .copied()
            .unwrap_or(usize::MAX);
        of_name.push((from, until));
    }
    ranges
}

/// The names of `a = b = value`, unless the value says which function they are:
/// `m.f`, `m.f if fast else None`, or one that is made from the name itself, as
/// `f = wrap(f)`.
fn assigned_names<'c>(mut node: tree_sitter::Node, content: &'c str) -> Vec<&'c str> {
    let mut names = Vec::new();
    while node.kind() == "assignment" {
        let (Some(left), Some(right)) = (
            node.child_by_field_name("left"),
            node.child_by_field_name("right"),
        ) else {
            return Vec::new();
        };
        target_names(left, content, &mut names);
        node = right;
    }
    if names.is_empty() || takes_attribute(node) {
        return Vec::new();
    }
    let value = node.utf8_text(content.as_bytes()).unwrap_or_default();
    let words: HashSet<&str> = value
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .collect();
    names.retain(|name| !words.contains(name));
    names
}

fn takes_attribute(value: tree_sitter::Node) -> bool {
    match value.kind() {
        "attribute" => true,
        "conditional_expression" => value
            .named_child(0)
            .is_some_and(|first| first.kind() == "attribute"),
        "expression_list" | "tuple" => {
            let mut cursor = value.walk();
            value
                .named_children(&mut cursor)
                .any(|item| item.kind() == "attribute")
        }
        _ => false,
    }
}

/// Add what the body of one function says of its names.
fn read_body<'c>(node: tree_sitter::Node, content: &'c str, read: &mut HashMap<&'c str, Scope>) {
    let text = |n: tree_sitter::Node| n.utf8_text(content.as_bytes()).ok();
    let mut values = Vec::new();
    let mut bind = |field: &str| {
        if let Some(target) = node.child_by_field_name(field) {
            target_names(target, content, &mut values);
        }
    };
    match node.kind() {
        // Scopes of their own.
        "function_definition" | "class_definition" => {
            if let Some(name) = node.child_by_field_name("name").and_then(text) {
                read.entry(name).or_default().function = true;
            }
            return;
        }
        "lambda"
        | "list_comprehension"
        | "set_comprehension"
        | "dictionary_comprehension"
        | "generator_expression" => return,
        "global_statement" | "nonlocal_statement" => {
            let mut cursor = node.walk();
            for name in node.named_children(&mut cursor).filter_map(text) {
                let scope = read.entry(name).or_default();
                if node.kind() == "global_statement" {
                    scope.global = true;
                } else {
                    scope.nonlocal = true;
                }
            }
        }
        "import_statement" => values.extend(imported_names(node, content)),
        "import_from_statement" => {
            for name in imported_names(node, content) {
                read.entry(name).or_default().imported = true;
            }
        }
        "case_clause" => {
            let mut cursor = node.walk();
            for pattern in node.named_children(&mut cursor) {
                if pattern.kind() == "case_pattern" {
                    capture_names(pattern, content, &mut values);
                }
            }
        }
        "assignment" | "augmented_assignment" | "for_statement" => bind("left"),
        "named_expression" => bind("name"),
        // `with .. as name` and `except .. as name`.
        "as_pattern" | "except_clause" => bind("alias"),
        _ => {}
    }
    for name in values {
        read.entry(name).or_default().value = true;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        read_body(child, content, read);
    }
}

/// Add the names that an assignment target binds; `a.name` and `a[name]` do not.
pub(crate) fn target_names<'c>(
    node: tree_sitter::Node,
    content: &'c str,
    names: &mut Vec<&'c str>,
) {
    match node.kind() {
        "identifier" => names.extend(node.utf8_text(content.as_bytes()).ok()),
        "attribute" | "subscript" => {}
        _ => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                target_names(child, content, names);
            }
        }
    }
}

pub(crate) fn parameter_names<'c>(parameters: tree_sitter::Node, content: &'c str) -> Vec<&'c str> {
    let mut names = Vec::new();
    let mut cursor = parameters.walk();
    for parameter in parameters.named_children(&mut cursor) {
        let target = match parameter.kind() {
            "default_parameter" | "typed_default_parameter" => {
                parameter.child_by_field_name("name")
            }
            "typed_parameter" => parameter.named_child(0),
            _ => Some(parameter),
        };
        if let Some(target) = target {
            target_names(target, content, &mut names);
        }
    }
    names
}

/// Walk up the tree to find the nearest enclosing function_definition and return its name.
fn find_py_enclosing_function(
    _node: tree_sitter::Node,
    above: &[tree_sitter::Node],
    content: &str,
) -> String {
    for parent in above.iter().rev() {
        if parent.kind() == "function_definition" {
            let mut cursor = parent.walk();
            for child in parent.children(&mut cursor) {
                if child.kind() == "identifier" {
                    return child
                        .utf8_text(content.as_bytes())
                        .unwrap_or("")
                        .to_string();
                }
            }
        }
    }
    "<module>".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::call_graph::{CallKind, ResolutionStatus};
    use std::path::Path;

    /// The kinds of the calls of `load` in `content`, in order.
    fn load_calls(content: &str) -> Vec<CallKind> {
        extract_calls(Path::new("test.py"), content, &[])
            .unwrap()
            .into_iter()
            .filter(|e| e.callee_name == "load")
            .map(|e| e.call_kind)
            .collect()
    }

    /// Whether the evidence of the call of `run` in `content` says that its
    /// object is an expression.
    fn on_an_expression(content: &str) -> bool {
        let calls = extract_calls(Path::new("test.py"), content, &[]).unwrap();
        let mut marked = calls
            .iter()
            .filter(|e| e.callee_name.ends_with("run"))
            .map(|e| e.evidence.ends_with(EXPRESSION_EVIDENCE));
        marked.next().expect("a call of `run`")
    }

    #[test]
    fn a_call_on_a_call_or_a_literal_is_marked() {
        for object in [
            "make()",
            "(make())",
            "(await make())",
            "a.b().c()",
            "Kit()",
            "type(self)()",
            "self.__class__()",
            "Kit[int]()",
            "getattr(a, 'b')()",
            "handlers[0]()",
            "(yield x)",
            "'a'",
            "f'{a}'",
            "'a' 'b'",
            "(1)",
            "(1.5)",
            "[1]",
            "{1: 2}",
            "{1}",
            "(1,)",
            "()",
            "[x for x in a]",
            "{x for x in a}",
            "{x: 1 for x in a}",
            "(x for x in a)",
            "(('a'))",
            "(y := make())",
            "(y := (await make()))",
            "(-1)",
        ] {
            let content = format!("async def f():\n    {object}.run()\n");
            assert!(on_an_expression(&content), "{content}");
        }
        for object in [
            "x",
            "x.y",
            "x[0]",
            "x[0].y",
            "a().b",
            "(a if b else c)",
            "(a or b)",
            "(await x)",
            "(x)",
            "(y := x)",
            "(-x)",
            "super()",
            "(super())",
            "super(A, self)",
            "self",
            "self.x",
        ] {
            let content = format!("class A(B):\n    async def f(self):\n        {object}.run()\n");
            assert!(!on_an_expression(&content), "{content}");
        }
    }

    #[test]
    fn a_call_of_a_parameter_or_local_is_a_call_of_a_value() {
        for content in [
            "def test_x(load):\n    load()\n",
            "def run(a, load=None):\n    load()\n",
            "def run(*, load: int = 1):\n    load()\n",
            "def run():\n    load = make()\n    load()\n",
            "def run():\n    a, load = make()\n    load()\n",
            "def run():\n    for load in all():\n        load()\n",
            "def run():\n    with open(p) as load:\n        load()\n",
            "def run(load):\n    def inner():\n        load()\n",
            "f = lambda load: load()\n",
            "x = [load() for load in all()]\n",
        ] {
            assert_eq!(load_calls(content), [CallKind::Dynamic], "{content}");
        }
    }

    #[test]
    fn a_call_that_no_local_reaches_stays_a_plain_call() {
        for content in [
            "def run():\n    load()\n",
            "load = 1\ndef run():\n    load()\n",
            "def run():\n    global load\n    load = make()\n    load()\n",
            "def run():\n    def load():\n        pass\n    load()\n",
            "def run():\n    self.load = 1\n    load()\n",
            "def run(a=load()):\n    pass\n",
            "def other(load):\n    pass\ndef run():\n    load()\n",
        ] {
            assert_eq!(load_calls(content), [CallKind::Direct], "{content}");
        }
    }

    /// The rows of `load` in `content`: its calls, then where it is handed over.
    fn load_rows(content: &str) -> Vec<&'static str> {
        extract_calls(Path::new("test.py"), content, &[])
            .unwrap()
            .into_iter()
            .filter(|e| e.callee_name == "load")
            .map(|e| match e.call_kind {
                _ if e.evidence.starts_with("value:") => "value",
                CallKind::Dynamic => "local",
                _ => "plain",
            })
            .collect()
    }

    /// 0797: what each kind of scope binds, also after it was read for one name.
    #[test]
    fn every_shape_of_a_scope_keeps_its_answer() {
        // Bound: the call is one of a value, and `g(load)` has no row.
        const LOCAL: &[&str] = &["local"];
        const FREE: &[&str] = &["plain", "value"];
        /// A body of `def run():`, one statement to a line.
        fn run(body: &str) -> String {
            format!("def run():\n    {}\n", body.replace('\n', "\n    "))
        }
        const USE: &str = "load()\ng(load)";
        for (parameters, expected) in [
            ("load", LOCAL),
            ("load=1", LOCAL),
            ("load: F", LOCAL),
            ("load: F = x", LOCAL),
            ("*load", LOCAL),
            ("**load", LOCAL),
            ("a: load", FREE),
        ] {
            let content = format!("def run({parameters}):\n    load()\n    g(load)\n");
            assert_eq!(load_rows(&content), expected, "{content}");
        }
        for (before, expected) in [
            ("a, load = m()", LOCAL),
            ("load += 1", LOCAL),
            ("self.load = 1", FREE),
            ("x[load] = 1", FREE),
            ("load[0] = 1", FREE),
            ("for load in a():\n    pass", LOCAL),
            ("with open(p) as load:\n    pass", LOCAL),
            ("try:\n    pass\nexcept E as load:\n    pass", LOCAL),
            ("if (load := m()):\n    pass", LOCAL),
            ("global load\nload = 1", FREE),
            ("load = 1\ndef load():\n    pass", FREE),
            ("load = 1\nclass load:\n    pass", FREE),
            ("class C:\n    load = 1", FREE),
            ("[x for load in a()]", FREE),
            ("[x for x in a() if (load := x)]", FREE),
            ("f = lambda: (load := 1)", FREE),
            // 0801: an import of a module binds a value, `from` says which
            // function.
            ("import load", LOCAL),
            ("import load.more", LOCAL),
            ("import m as load", LOCAL),
            ("from m import load", FREE),
            ("from m import f as load", FREE),
            ("match x:\n    case load:\n        pass", LOCAL),
            ("match x:\n    case Point(a=load):\n        pass", LOCAL),
            ("match x:\n    case Point(load):\n        pass", LOCAL),
            ("match x:\n    case [*load]:\n        pass", LOCAL),
            ("match x:\n    case {**load}:\n        pass", LOCAL),
            ("match x:\n    case {\"a\": load}:\n        pass", LOCAL),
            ("match x:\n    case 1 as load:\n        pass", LOCAL),
            (
                "match x:\n    case (1, load) | [load]:\n        pass",
                LOCAL,
            ),
            ("match x:\n    case load.a:\n        pass", FREE),
            ("match x:\n    case load(a=1):\n        pass", FREE),
            ("match x:\n    case Point(load=1):\n        pass", FREE),
        ] {
            let content = run(&format!("{before}\n{USE}"));
            assert_eq!(load_rows(&content), expected, "{content}");
        }
        for (content, expected) in [
            (run(&format!("{USE}\nload = 1")), LOCAL),
            (
                "def run(x=load):\n    load()\n    g(load)\n".to_string(),
                &["plain", "value", "value"][..],
            ),
            (
                run("def inner():\n    nonlocal load\n    load = 1\n    load()\n    g(load)"),
                FREE,
            ),
            (
                run("load = 1\ndef inner():\n    nonlocal load\n    load()\n    g(load)"),
                LOCAL,
            ),
            (
                "def run(load):\n    def inner():\n        load()\n        g(load)\n".to_string(),
                LOCAL,
            ),
            (
                "def run(load):\n    def load():\n        pass\n    load()\n    g(load)\n"
                    .to_string(),
                FREE,
            ),
            (run("[load() for load in a()]"), LOCAL),
            (run("{load: load() for load in a()}"), LOCAL),
            (run("(load() for x in a() for load in x)"), LOCAL),
            (run("[load() for a, load in x]"), LOCAL),
            (run("return lambda: load()"), &["plain"][..]),
            ("f = lambda load: load()\n".to_string(), LOCAL),
            ("load = 1\nload()\n".to_string(), LOCAL),
            (
                run("def inner():\n    from m import load\n    load()\n    g(load)"),
                FREE,
            ),
            (
                "def run(load):\n    def inner():\n        from m import load\n        load()\n        g(load)\n"
                    .to_string(),
                FREE,
            ),
        ] {
            assert_eq!(load_rows(&content), expected, "{content}");
        }
    }

    /// 0801: outside any function a name is bound from the statement that
    /// binds it, when that statement always runs.
    #[test]
    fn a_binding_outside_any_function_holds_from_its_statement() {
        for (content, expected) in [
            ("load = make()\nload()\ng(load)\n", &["local"][..]),
            ("load()\ng(load)\nload = make()\n", &["plain", "value"]),
            ("a = load = make()\ng(load)\n", &[]),
            ("load = wrap(load)\ng(load)\n", &["value", "value"]),
            ("load = m.load\ng(load)\n", &["value"]),
            ("load = m.load if m else None\ng(load)\n", &["value"]),
            ("load: F\ng(load)\n", &["value"]),
            (
                "def load():\n    pass\nload = make()\ng(load)\n",
                &["value"],
            ),
            (
                "load = None\ntry:\n    import u\nexcept E:\n    def load():\n        pass\ng(load)\nload()\n",
                &["plain", "value"],
            ),
            (
                "load = None\nif x:\n    @d\n    def load():\n        pass\ng(load)\n",
                &["value"],
            ),
            (
                "load = None\ndef run():\n    def load():\n        pass\ng(load)\n",
                &[],
            ),
            ("if x:\n    load = None\ng(load)\n", &["value"]),
            (
                "try:\n    from m import load\nexcept E:\n    load = None\ng(load)\n",
                &["value"],
            ),
            ("load = None\nfrom m import load\ng(load)\n", &["value"]),
            (
                "load = None\ntry:\n    import load\nexcept E:\n    pass\ng(load)\n",
                &["value"],
            ),
            ("load = None\ng(load)\nfrom m import load\n", &[]),
            ("for load in a():\n    pass\ng(load)\nload()\n", &["local"]),
            (
                "with o() as load:\n    g(load)\n    load()\ng(load)\n",
                &["local"],
            ),
            (
                "if x:\n    with o() as load:\n        g(load)\n    g(load)\n",
                &["value"],
            ),
            (
                "try:\n    pass\nexcept E as load:\n    g(load)\n    load()\ng(load)\n",
                &["local", "value"],
            ),
            // A function sees what the module has in the end; it keeps the link.
            (
                "load = make()\ndef run():\n    load()\n    g(load)\n",
                &["plain", "value"],
            ),
        ] {
            assert_eq!(load_rows(content), expected, "{content}");
        }
    }

    #[test]
    fn a_long_flat_function_is_read() {
        let body: String = (0..3_000)
            .map(|i| format!("    v{i} = make()\n    g(v{i}, w{i})\n"))
            .collect();
        let content = format!("def run():\n{body}");
        let edges = extract_calls(Path::new("test.py"), &content, &[]).unwrap();
        // Two calls and the one unbound name of each pair.
        assert_eq!(edges.len(), 9_000);
    }

    /// What `content` hands over by name, in the order of the text.
    fn values(content: &str) -> Vec<String> {
        extract_calls(Path::new("test.py"), content, &[])
            .unwrap()
            .into_iter()
            .filter_map(|e| e.evidence.strip_prefix("value:").map(str::to_string))
            .collect()
    }

    /// 0797: every place where a function can be handed over by name.
    #[test]
    fn a_name_that_stands_as_a_value_is_read() {
        for (content, expected) in [
            ("def run():\n    g(f, key=h, *a)\n", &["f", "h"][..]),
            (
                "def run():\n    x = {\"k\": f}\n    y = [g, (h, i), {j}]\n",
                &["f", "g", "h", "i", "j"],
            ),
            (
                "def run(a=f):\n    b = g\n    b += h\n    if (n := k):\n        return m, o\n",
                &["f", "g", "h", "k", "m", "o"],
            ),
            ("def run():\n    return x if c else y\n", &["x", "y"]),
            ("def run():\n    return lambda: f\n", &["f"]),
            (
                "def run():\n    z = a or b\n    w = c + d\n",
                &["a", "b", "c", "d"],
            ),
        ] {
            assert_eq!(values(content), expected, "{content}");
        }
    }

    /// 0798: outside a function a value is read by the same rules.
    #[test]
    fn a_value_outside_any_function_is_read() {
        for (content, expected) in [
            ("handlers = [f]\n", &["f"][..]),
            ("class C(Base):\n    h = f\n", &["f"]),
            (
                "app.add_url_rule(path, view_func=index)\n",
                &["path", "index"],
            ),
            ("x: A | B = None\n", &[]),
            ("for f in all():\n    g(f)\n", &[]),
            (
                "@f\ndef run():\n    pass\n\nclass C:\n    @g\n    @a.h\n    def m(self):\n        pass\n",
                &["f", "g"],
            ),
        ] {
            assert_eq!(values(content), expected, "{content}");
        }
    }

    #[test]
    fn a_name_that_is_no_value_of_a_function_is_not_read() {
        for content in [
            "def run(f):\n    g(f)\n",
            "def run():\n    f = make()\n    g(f)\n",
            "def run():\n    [g(f) for f in all()]\n",
            "def run():\n    a.f\n    f.g()\n    f[0]\n    if f:\n        pass\n",
            "def run():\n    x: A | B = 1\n",
            "class C(Base):\n    pass\n",
            "def run():\n    import f\n    from m import g\n    class D(Base):\n        pass\n",
            "def run():\n    g(name=1)\n",
        ] {
            assert_eq!(values(content), Vec::<String>::new(), "{content}");
        }
    }

    #[test]
    fn a_construction_of_a_class_of_the_file_is_marked() {
        let content = "from m import D\n\
class A:\n    def __init__(self):\n        pass\n\
class B(A):\n    pass\n\
class C(D):\n    def __init__(self):\n        super().__init__()\n\
class E(A, D):\n    def __init__(self):\n        super().__init__()\n\
class F(A[int]):\n    pass\n\
def f():\n    A()\n    B()\n    D()\n    F()\n";
        let found: Vec<String> = extract_calls(Path::new("a.py"), content, &[])
            .unwrap()
            .into_iter()
            .filter(|e| e.evidence.contains(" #"))
            .map(|e| e.evidence)
            .collect();
        assert_eq!(
            found,
            [
                "method_call:super().__init__() #initbase:D",
                // Of several bases the first, as for every method (0823).
                "method_call:super().__init__() #this:A.__init__",
                "call_expr:A() #init:A.__init__",
                "call_expr:B() #init:A.__init__",
                "call_expr:F() #init:A.__init__",
            ]
        );
    }

    #[test]
    fn a_call_and_super_ask_for_different_constructors() {
        let content = "class A:\n    def __new__(cls):\n        pass\n\
class B(A):\n    def __init__(self):\n        super().__init__()\n\
class C(A):\n    pass\n\
class E(Enum):\n    def __init__(self, v):\n        pass\n\
class G(FeatureFlag):\n    def __init__(self):\n        pass\n\
def f():\n    A()\n    C()\n    E(1)\n    G()\n";
        let found: Vec<String> = extract_calls(Path::new("a.py"), content, &[])
            .unwrap()
            .into_iter()
            .map(|e| e.evidence)
            .filter(|evidence| evidence.contains(" #init"))
            .collect();
        assert_eq!(
            found,
            [
                "call_expr:A() #init:A.__new__",
                "call_expr:C() #init:A.__new__",
                "call_expr:G() #init:G.__init__"
            ]
        );
    }

    /// Whatever else the file calls `K`, and wherever: no constructor by that name.
    #[test]
    fn a_class_name_that_is_bound_twice_marks_nothing() {
        let init = "    def __init__(self):\n        ";
        let class = format!("class K:\n{init}pass\n");
        let uses = format!("class M(K):\n{init}super().__init__()\ndef u():\n    K()\n");
        let marks = |content: &str| {
            extract_calls(Path::new("a.py"), content, &[])
                .unwrap()
                .iter()
                .filter(|e| e.evidence.contains("#init:K."))
                .count()
        };
        assert_eq!(marks(&format!("{class}{uses}")), 2);
        for other in [
            "def f():\n    K = make()\n",
            "def f():\n    K: int = 1\n",
            "def f():\n    K += 1\n",
            "def f():\n    a, (K, b) = c\n",
            "def f():\n    if (K := g()):\n        pass\n",
            "def f():\n    from m import K\n",
            "def f():\n    import a as K\n",
            "def f():\n    def K():\n        pass\n",
            "def f():\n    class K:\n        pass\n",
            "def f(K):\n    pass\n",
            "def f(a, *K):\n    pass\n",
            "def f(K: int = 1):\n    pass\n",
            "f = lambda K: 1\n",
            "for K in a:\n    pass\n",
            "f = [K for K in a]\n",
            "with a as K:\n    pass\n",
            "try:\n    pass\nexcept E as K:\n    pass\n",
            "match a:\n    case [K]:\n        pass\n",
            "match a:\n    case P(x=K):\n        pass\n",
            "class N:\n    K = 1\n",
            "class N:\n    def K(self):\n        pass\n",
            "from m import K\n",
            "K = 1\n",
        ] {
            assert_eq!(marks(&format!("{class}{other}{uses}")), 0, "{other}");
        }
        // These bind nothing else.
        for same in [
            "def f():\n    global K\n    return K\n",
            "def f(a: K, b=K):\n    a.K = K\n    a[K] = 1\n    return g(K=1)\n",
            "match a:\n    case K():\n        pass\n",
        ] {
            assert_eq!(marks(&format!("{class}{same}{uses}")), 2, "{same}");
        }
    }

    #[test]
    fn test_extract_calls_function() {
        let content = r#"
def helper():
    return 42

def caller():
    return helper()
"#;

        let edges = extract_calls(Path::new("test.py"), content, &[]).unwrap();
        let direct: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.call_kind == CallKind::Direct && e.callee_name == "helper")
            .collect();
        assert!(!direct.is_empty(), "should find a DIRECT call to helper");
        assert_eq!(direct[0].caller_name, "caller");
        assert_eq!(direct[0].resolution_status, ResolutionStatus::Resolved);
    }

    #[test]
    fn test_extract_calls_method() {
        let content = r#"
class Service:
    def process(self):
        pass

def caller():
    s = Service()
    s.process()
"#;

        let edges = extract_calls(Path::new("test.py"), content, &[]).unwrap();
        let method: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.call_kind == CallKind::MethodCall && e.callee_name == "s.process")
            .collect();
        assert!(
            !method.is_empty(),
            "should find a METHOD_CALL to s.process (dotted form)"
        );
    }

    #[test]
    fn test_extract_calls_external_member_dotted() {
        // DoD-9: json.loads must be stored as dotted form, not bare "loads".
        let content = r#"
def caller():
    return json.loads(x)
"#;
        let edges = extract_calls(Path::new("test.py"), content, &[]).unwrap();
        let loads: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.callee_name == "json.loads")
            .collect();
        assert!(
            !loads.is_empty(),
            "should store callee as json.loads, got: {:?}",
            edges.iter().map(|e| &e.callee_name).collect::<Vec<_>>()
        );
        assert!(
            edges.iter().all(|e| e.callee_name != "loads"),
            "must not store bare loads"
        );
    }

    /// R1-07: extract `json.loads` + resolve with same-file Function `loads` → Unresolved.
    #[test]
    fn e2e_extract_json_loads_resolve_same_file_function_unresolved() {
        use crate::index::call_graph::ResolutionStatus;
        use crate::index::resolve::{
            ResolveCandidate, ResolveInput, build_resolve_maps, resolve_callee,
        };

        let content = r#"
def loads(x):
    return x

def caller():
    return json.loads(x)
"#;
        let edges = extract_calls(Path::new("test.py"), content, &[]).unwrap();
        let callee = edges
            .iter()
            .find(|e| e.callee_name.contains("loads") && e.caller_name == "caller")
            .expect("caller→loads edge");
        assert_eq!(callee.callee_name, "json.loads");

        let (by_bare, by_qn) = build_resolve_maps(vec![ResolveCandidate {
            symbol_id: 1,
            file_id: 10,
            symbol_name: "loads".to_string(),
            qualified_name: "loads".to_string(),
            symbol_kind: "Function".to_string(),
        }]);
        let bindings = std::collections::HashMap::new();
        let modules = std::collections::HashMap::new();
        let r = resolve_callee(ResolveInput {
            callee_name: &callee.callee_name,
            caller_file_id: 10,
            candidates_by_bare_name: &by_bare,
            candidates_by_qualified: &by_qn,
            caller_module_path: None,
            caller_bindings: &bindings,
            module_path_by_file: &modules,
            rust_method_call: None,
            files: &std::collections::HashMap::new(),
            imports: None,
            reach: None,
        });
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        assert_eq!(r.callee_symbol_id, None);
    }

    #[test]
    fn test_extract_calls_dynamic_dispatch() {
        let content = r#"
def caller():
    fn = getattr(obj, "method_name")
    fn()
"#;

        let edges = extract_calls(Path::new("test.py"), content, &[]).unwrap();
        let getattr_edge: Vec<&CallEdge> = edges
            .iter()
            .filter(|e| e.callee_name == "getattr" && e.call_kind == CallKind::Dynamic)
            .collect();
        assert!(
            !getattr_edge.is_empty(),
            "should find a DYNAMIC call to getattr"
        );
    }
}
