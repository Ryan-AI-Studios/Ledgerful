//! Whether a call can see the functions of its name that the calling file has
//! (0801). A function inside another one is seen from that one and from all that
//! is inside it. A Python function of the file is also not what a name means
//! where a function around the call imports it.
//!
//! What is not certain stays in sight, as the lookup by name had it.

use super::builder::CallerLookupRow;
use crate::index::languages::{self, typescript};
use std::cell::OnceCell;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tree_sitter::{Node, Parser};

/// Bytes of a function, the end exclusive.
type Span = (usize, usize);

/// The function around each function of a name, `None` for none.
type Holders<'w> = HashMap<&'w str, Vec<Option<Span>>>;

/// Whether the byte `at` is in `span`.
fn holds(span: Span, at: usize) -> bool {
    span.0 <= at && at < span.1
}

/// What the text of a file says about where its names can be seen.
struct Places<'c> {
    /// Every function, also one that is no symbol, by start, an outer one first.
    functions: Vec<Span>,
    /// The index of the one around each.
    around: Vec<Option<usize>>,
    /// The Python functions that import a name, by name.
    imports: HashMap<&'c str, Vec<Span>>,
    /// The names that a function gives to all: `global name`, `window.name = ..`.
    shared: HashSet<(Span, &'c str)>,
    /// The names of the functions that have one: that of the variable that holds
    /// an arrow function or a function expression.
    names: HashMap<Span, &'c str>,
    /// The assignments to a name, see [`Places::seen_in`].
    given: HashMap<&'c str, Vec<Given<'c>>>,
    /// The functions of `exports.name = ..`, which gives the file no `name`
    /// (0802).
    exported: HashSet<Span>,
}

/// `name = value` in `scope`, a function or `None` for the file.
struct Given<'c> {
    scope: Option<Span>,
    value: Span,
    /// The functions that the value is a call of, see [`called_names`].
    called: Vec<&'c str>,
}

impl Places<'_> {
    /// The innermost function around `span` that is not `span` itself.
    fn holder(&self, span: Span) -> Option<Span> {
        let mut open = self
            .functions
            .partition_point(|function| function.0 <= span.0)
            .checked_sub(1);
        while let Some(i) = open {
            let function = self.functions[i];
            if function.1 >= span.1 && function != span {
                return Some(function);
            }
            open = self.around[i];
        }
        None
    }

    /// The function that can see all of `name`, which stands in the function
    /// `holder`, `None` for the whole file. That is `holder`, unless it hands the
    /// name out: `var Row = (function () { function Row() {} return Row; })()`
    /// and `decode = _make()` of Python.
    fn seen_in(&self, name: &str, holder: Option<Span>) -> Option<Span> {
        let function = holder?;
        if self.shared.contains(&(function, name)) {
            return None;
        }
        let own_name = self.names.get(&function).copied();
        let hands_out = |given: &&Given<'_>| {
            let outside = given
                .scope
                .is_none_or(|scope| scope != function && holds(scope, function.0));
            let around = given.value.0 <= function.0 && function.1 <= given.value.1;
            outside && (around || own_name.is_some_and(|own| given.called.contains(&own)))
        };
        let found = self
            .given
            .get(name)
            .and_then(|given| given.iter().find(hands_out));
        match found {
            Some(given) => given.scope,
            None => holder,
        }
    }

    /// The innermost function around `at` that imports `name`.
    fn import_around(&self, name: &str, at: usize) -> Option<Span> {
        self.imports
            .get(name)?
            .iter()
            .copied()
            .filter(|function| holds(*function, at))
            .max_by_key(|function| function.0)
    }
}

/// What can be seen in one file, read when first asked.
pub(crate) struct Sight<'c, 'r, 'w> {
    path: &'c Path,
    content: &'c str,
    /// The rows of the functions that are no methods, by name.
    own: HashMap<&'r str, Vec<Span>>,
    places: OnceCell<Option<Places<'c>>>,
    holders: OnceCell<Holders<'w>>,
}

/// A function that a plain call can reach, so no method.
fn is_plain_function(row: &CallerLookupRow) -> bool {
    row.symbol_kind == "Function" && !row.qualified_name.contains('.')
}

/// The span of a row. Without one, a span that no function is around.
fn span_of(row: &CallerLookupRow) -> Span {
    row.span
        .and_then(|(start, end)| usize::try_from(start).ok().zip(usize::try_from(end).ok()))
        .unwrap_or((0, usize::MAX))
}

impl<'c, 'r, 'w> Sight<'c, 'r, 'w> {
    /// `rows` are the symbols of the file.
    pub(crate) fn new(path: &'c Path, content: &'c str, rows: &'r [CallerLookupRow]) -> Self {
        let mut own: HashMap<&'r str, Vec<Span>> = HashMap::new();
        for row in rows.iter().filter(|row| is_plain_function(row)) {
            own.entry(row.symbol_name.as_str())
                .or_default()
                .push(span_of(row));
        }
        Self {
            path,
            content,
            own,
            places: OnceCell::new(),
            holders: OnceCell::new(),
        }
    }

    /// Whether the file has functions `name` and none of them can be seen from
    /// the byte `at`. `written` gives all symbols of the file: functions of one
    /// name can share a row.
    pub(crate) fn hides(
        &self,
        name: &str,
        at: Option<usize>,
        written: impl FnOnce() -> &'w [CallerLookupRow],
    ) -> bool {
        let (Some(rows), Some(at)) = (self.own.get(name), at) else {
            return false;
        };
        let Some(places) = self
            .places
            .get_or_init(|| places(self.path, self.content))
            .as_ref()
        else {
            return false;
        };
        let import = places.import_around(name, at);
        // A row is one of the functions: outside all others, it is in sight.
        let top = |row: &Span| places.holder(*row).is_none() && !places.exported.contains(row);
        if import.is_none() && rows.iter().any(top) {
            return false;
        }
        let holders = self
            .holders
            .get_or_init(|| holders_of(written(), places))
            .get(name);
        let Some(holders) = holders else {
            return false;
        };
        !holders.iter().any(|holder| match (*holder, import) {
            // The function that imports, or one inside it, has its own.
            (Some(function), Some(import)) => {
                import.0 <= function.0 && function.1 <= import.1 && holds(function, at)
            }
            (Some(function), None) => holds(function, at),
            (None, import) => import.is_none(),
        })
    }
}

fn holders_of<'w>(written: &'w [CallerLookupRow], places: &Places<'_>) -> Holders<'w> {
    let mut holders = Holders::new();
    for row in written.iter().filter(|row| is_plain_function(row)) {
        let name = row.symbol_name.as_str();
        let span = span_of(row);
        // A holder of no bytes: the name is seen nowhere.
        let holder = if places.exported.contains(&span) {
            Some((0, 0))
        } else {
            places.seen_in(name, places.holder(span))
        };
        holders.entry(name).or_default().push(holder);
    }
    holders
}

fn text<'c>(node: Node, content: &'c str) -> &'c str {
    node.utf8_text(content.as_bytes()).unwrap_or_default()
}

/// The names that the target of an assignment has: `a`, `a, b`, `{ a, b: c }`.
fn target_names<'c>(target: Node, content: &'c str) -> Vec<&'c str> {
    let mut names = Vec::new();
    let mut cursor = target.walk();
    let mut nodes = vec![target];
    while let Some(node) = nodes.pop() {
        match node.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => {
                names.push(text(node, content));
            }
            "pattern_list" | "tuple_pattern" | "object_pattern" | "array_pattern" => {
                nodes.extend(node.named_children(&mut cursor));
            }
            "pair_pattern" => nodes.extend(node.child_by_field_name("value")),
            // `{ a = 1 }` and `{ a: b = 1 }`.
            "object_assignment_pattern" | "assignment_pattern" => {
                nodes.extend(node.child_by_field_name("left"));
            }
            _ => {}
        }
    }
    names
}

/// The object whose properties every script of a page can see.
fn is_global(object: &str) -> bool {
    matches!(object, "window" | "globalThis")
}

/// The names that `Object.assign(window, { a, b: value })` gives to all.
fn assigned_to_all<'c>(call: Node, content: &'c str) -> Vec<&'c str> {
    let called = call.child_by_field_name("function");
    let (Some(called), Some(arguments)) = (called, call.child_by_field_name("arguments")) else {
        return Vec::new();
    };
    let mut cursor = call.walk();
    let given: Vec<Node> = arguments
        .named_children(&mut cursor)
        .filter(|argument| !argument.is_extra())
        .collect();
    let [target, values @ ..] = given.as_slice() else {
        return Vec::new();
    };
    if text(called, content) != "Object.assign" || !is_global(text(*target, content)) {
        return Vec::new();
    }
    let mut names = Vec::new();
    for value in values.iter().filter(|value| value.kind() == "object") {
        for property in value.named_children(&mut cursor) {
            let name = match property.kind() {
                "pair" => property.child_by_field_name("key"),
                "shorthand_property_identifier" => Some(property),
                _ => None,
            };
            names.extend(name.map(|name| text(name, content)));
        }
    }
    names
}

/// The functions of which `value` can be the result: that of `make()`, also in
/// `await make()`, `make() as Api` and `old || make()`.
fn called_names<'c>(value: Node, content: &'c str) -> Vec<&'c str> {
    let mut names = Vec::new();
    let mut cursor = value.walk();
    let mut nodes = vec![value];
    while let Some(node) = nodes.pop() {
        match node.kind() {
            "call_expression" | "call" => {
                let mut function = node.child_by_field_name("function");
                // `await make<T>()` is read as a call of `await make`.
                if let Some(waited) = function.filter(|f| f.kind() == "await_expression") {
                    function = waited
                        .named_children(&mut cursor)
                        .find(|child| !child.is_extra());
                }
                names.extend(
                    function
                        .filter(|function| function.kind() == "identifier")
                        .map(|function| text(function, content)),
                );
            }
            // The condition is no result.
            "ternary_expression" => {
                nodes.extend(node.child_by_field_name("consequence"));
                nodes.extend(node.child_by_field_name("alternative"));
            }
            "conditional_expression" => {
                let parts = node.named_children(&mut cursor);
                let parts: Vec<Node> = parts.filter(|part| !part.is_extra()).collect();
                nodes.extend(parts.first());
                nodes.extend(parts.get(2));
            }
            "binary_expression" => {
                let operator = node.child_by_field_name("operator");
                if operator.is_some_and(|o| matches!(o.kind(), "||" | "??" | "&&")) {
                    nodes.extend(node.named_children(&mut cursor));
                }
            }
            "await_expression"
            | "await"
            | "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression"
            | "boolean_operator" => nodes.extend(node.named_children(&mut cursor)),
            _ => {}
        }
    }
    names
}

/// The target and the value of an assignment, `None` for another node.
fn assignment<'t>(node: Node<'t>) -> Option<(Node<'t>, Node<'t>)> {
    let (target, value) = match node.kind() {
        "variable_declarator" => ("name", "value"),
        "assignment" | "assignment_expression" => ("left", "right"),
        _ => return None,
    };
    node.child_by_field_name(target)
        .zip(node.child_by_field_name(value))
}

/// `None` when the file cannot be parsed.
fn places<'c>(path: &Path, content: &'c str) -> Option<Places<'c>> {
    let (language, kinds) = languages::function_grammar(path)?;
    let mut parser = Parser::new();
    parser.set_language(&language).ok()?;
    let tree = crate::index::syntax_tree::parse(&mut parser, content).ok()?;

    let mut functions = Vec::new();
    let mut imports: HashMap<&'c str, Vec<Span>> = HashMap::new();
    let mut shared: HashSet<(Span, &'c str)> = HashSet::new();
    let mut names: HashMap<Span, &'c str> = HashMap::new();
    let mut given: HashMap<&'c str, Vec<Given<'c>>> = HashMap::new();
    let mut taken: Vec<(&'c str, Span)> = Vec::new();
    let mut cursor = tree.walk();
    // Without recursion: a tree can nest deeper than the stack. With each node,
    // the function around it.
    let mut nodes = vec![(tree.root_node(), None::<Span>)];
    while let Some((node, holder)) = nodes.pop() {
        let mut inside = holder;
        if let Some((target, value)) = assignment(node) {
            let called = called_names(value, content);
            if target.kind() == "identifier"
                && let Some(function) = typescript::function_value(value)
            {
                let span = (function.start_byte(), function.end_byte());
                names.insert(span, text(target, content));
            }
            if holder.is_none()
                && let Some(name) = typescript::exported_name(target, content)
                && let Some(function) = typescript::function_value(value)
            {
                taken.push((name, (function.start_byte(), function.end_byte())));
            }
            for name in target_names(target, content) {
                given.entry(name).or_default().push(Given {
                    scope: holder,
                    value: (value.start_byte(), value.end_byte()),
                    called: called.clone(),
                });
            }
        }
        if kinds.contains(&node.kind()) {
            let span = (node.start_byte(), node.end_byte());
            functions.push(span);
            if let Some(name) = node.child_by_field_name("name") {
                names.entry(span).or_insert(text(name, content));
            }
            inside = Some(span);
        } else if let Some(function) = holder {
            match node.kind() {
                "import_from_statement" => {
                    let mut names = node.walk();
                    for name in node.children_by_field_name("name", &mut names) {
                        let bound = name.child_by_field_name("alias").unwrap_or(name);
                        imports
                            .entry(text(bound, content))
                            .or_default()
                            .push(function);
                    }
                }
                "global_statement" => {
                    let mut names = node.walk();
                    for name in node.named_children(&mut names) {
                        shared.insert((function, text(name, content)));
                    }
                }
                "assignment_expression" => {
                    if let Some(left) = node.child_by_field_name("left")
                        && left.kind() == "member_expression"
                        && let Some(object) = left.child_by_field_name("object")
                        && is_global(text(object, content))
                        && let Some(property) = left.child_by_field_name("property")
                    {
                        shared.insert((function, text(property, content)));
                    }
                }
                "call_expression" => {
                    let names = assigned_to_all(node, content);
                    shared.extend(names.into_iter().map(|name| (function, name)));
                }
                _ => {}
            }
        }
        nodes.extend(node.children(&mut cursor).map(|child| (child, inside)));
    }

    // `var name = exports.name = ..` gives the file the name all the same.
    let exported = taken
        .into_iter()
        .filter(|(name, function)| {
            !given.get(name).is_some_and(|all| {
                all.iter()
                    .any(|g| g.value.0 <= function.0 && function.1 <= g.value.1)
            })
        })
        .map(|(_, function)| function)
        .collect();
    // `global name` before an import makes it the module's.
    for (name, holders) in &mut imports {
        holders.retain(|function| !shared.contains(&(*function, *name)));
    }
    functions.sort_unstable_by_key(|function: &Span| (function.0, Reverse(function.1)));
    let mut around: Vec<Option<usize>> = Vec::with_capacity(functions.len());
    for (i, function) in functions.iter().enumerate() {
        let mut parent = i.checked_sub(1);
        while let Some(open) = parent
            && functions[open].1 < function.1
        {
            parent = around[open];
        }
        around.push(parent);
    }
    Some(Places {
        functions,
        around,
        imports,
        shared,
        names,
        given,
        exported,
    })
}
