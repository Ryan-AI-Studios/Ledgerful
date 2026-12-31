//! The expression that a Go method is called on (0877). A local name is
//! replaced by what it was given where it is declared; its type cannot change
//! after that.

use super::common::node_text;
use super::facts::{GoExpr, GoStart, GoStep, GoType, Written, import_words, inner};
use super::names::GoNames;
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

/// The longest chain, also over local names.
const CHAIN_LIMIT: usize = 32;
/// The longest stored expression.
const TEXT_LIMIT: usize = 2_000;

/// What a local name is given where it is declared.
#[derive(Debug, Clone, Copy)]
enum Given<'t> {
    /// Its written type, and the byte where the names of that are looked up: a
    /// variable can have the name of its type.
    Type(Node<'t>, usize),
    /// `...T`
    Variadic(Node<'t>, usize),
    /// An expression, and which of its values.
    Value(Node<'t>, usize),
    /// What is ranged over, and whether it is the first or the second name.
    Range(Node<'t>, usize),
    /// The value of a type switch, outside a case of one type.
    Switched(Node<'t>),
    /// A constant or a type that nothing tells more of.
    Nothing,
}

#[derive(Debug, Clone, Copy)]
struct Declaration<'t> {
    from: usize,
    to: usize,
    given: Given<'t>,
}

/// The names that a `var_spec` or `const_spec` declares. The grammar gives the
/// field `name` of a constant to the commas too, and a query by that field finds
/// only the first name.
fn names_of(spec: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = spec.walk();
    spec.named_children(&mut cursor)
        .filter(|child| child.kind() == "identifier")
        .collect()
}

/// The spec that says the type and value of the names of `spec`: itself, or for
/// a constant without both the one before it in its `const (..)`, which Go
/// repeats. `last` holds that one between the calls, which come in the order of
/// the source.
pub(super) fn says_what<'t>(spec: Node<'t>, last: &mut Option<Node<'t>>) -> Node<'t> {
    if spec.kind() != "const_spec" {
        return spec;
    }
    if ["type", "value"]
        .iter()
        .any(|field| spec.child_by_field_name(field).is_some())
    {
        *last = Some(spec);
    }
    last.unwrap_or(spec)
}

/// The local declarations of a file, by name.
#[derive(Debug, Default)]
pub(crate) struct Declarations<'t> {
    /// Once [`Declarations::sort`] ran, in the order of `from`.
    by_name: HashMap<String, Vec<Declaration<'t>>>,
    /// The names that a block declares, by where it starts and ends.
    in_scope: HashSet<((usize, usize), String)>,
    /// The last constant with a type or value.
    constant: Option<Node<'t>>,
}

/// The named children in the field `field` of `node`.
fn fields<'t>(node: Node<'t>, field: &str) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.children_by_field_name(field, &mut cursor)
        .filter(Node::is_named)
        .collect()
}

/// The expressions of a list, or the one expression.
fn listed(node: Node<'_>) -> Vec<Node<'_>> {
    if node.kind() != "expression_list" {
        return vec![node];
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| child.kind() != "comment")
        .collect()
}

/// Each name with its value: one each, or one expression for all.
fn paired<'t>(names: &[Node<'t>], values: Option<Node<'t>>) -> Vec<(Node<'t>, Given<'t>)> {
    let values = values.map(listed).unwrap_or_default();
    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let given = match values.as_slice() {
                [one] => Given::Value(*one, i),
                all if all.len() == names.len() => Given::Value(all[i], 0),
                _ => Given::Nothing,
            };
            (*name, given)
        })
        .collect()
}

impl<'t> Declarations<'t> {
    /// Declares `name` in the block `scope`, from the byte `from` on.
    fn add(
        &mut self,
        name: Node,
        content: &str,
        scope: (usize, usize),
        from: usize,
        given: Given<'t>,
    ) {
        let name = node_text(name, content);
        if name != "_" {
            self.in_scope.insert((scope, name.clone()));
            let declaration = Declaration {
                from,
                to: scope.1,
                given,
            };
            self.by_name.entry(name).or_default().push(declaration);
        }
    }

    pub(super) fn sort(&mut self) {
        for declarations in self.by_name.values_mut() {
            declarations.sort_by_key(|declaration| declaration.from);
        }
    }

    /// What `node` declares, in the block `scope`; `None` outside every
    /// function. The nodes come in the order of the source. The ranges are those
    /// of [`GoNames`].
    pub(super) fn take(&mut self, node: Node<'t>, scope: Option<(usize, usize)>, content: &str) {
        match node.kind() {
            "function_declaration" | "method_declaration" | "func_literal" => {
                self.parameters(node, content);
            }
            _ => {}
        }
        let Some(scope) = scope else {
            return;
        };
        let after = node.end_byte();
        match node.kind() {
            "short_var_declaration" | "receive_statement" | "range_clause" => {
                let mut cursor = node.walk();
                let declares = node.kind() == "short_var_declaration"
                    || node.children(&mut cursor).any(|child| child.kind() == ":=");
                let (Some(left), Some(right)) = (
                    node.child_by_field_name("left"),
                    node.child_by_field_name("right"),
                ) else {
                    return;
                };
                if !declares {
                    return;
                }
                let names = listed(left);
                if node.kind() == "range_clause" {
                    for (i, name) in names.into_iter().enumerate() {
                        self.add(name, content, scope, after, Given::Range(right, i));
                    }
                } else {
                    let short = node.kind() == "short_var_declaration";
                    for (name, given) in paired(&names, Some(right)) {
                        // `:=` only assigns a name that the block declares
                        // already, which keeps its type.
                        let key = (scope, node_text(name, content));
                        if !(short && self.in_scope.contains(&key)) {
                            self.add(name, content, scope, after, given);
                        }
                    }
                }
            }
            "var_spec" | "const_spec" => {
                let names = names_of(node);
                let from = says_what(node, &mut self.constant);
                if let Some(written) = from.child_by_field_name("type") {
                    let given = Given::Type(written, written.start_byte());
                    for name in names {
                        self.add(name, content, scope, after, given);
                    }
                } else {
                    for (name, given) in paired(&names, from.child_by_field_name("value")) {
                        self.add(name, content, scope, after, given);
                    }
                }
            }
            "type_spec" | "type_alias" => {
                if let Some(name) = node.child_by_field_name("name") {
                    self.add(name, content, scope, node.start_byte(), Given::Nothing);
                }
            }
            "type_switch_statement" => self.switch(node, content),
            _ => {}
        }
    }

    fn parameters(&mut self, function: Node<'t>, content: &str) {
        let Some(body) = function.child_by_field_name("body") else {
            return;
        };
        let range = (body.start_byte(), body.end_byte());
        let mut cursor = function.walk();
        for field in ["receiver", "parameters", "result"] {
            let Some(list) = function.child_by_field_name(field) else {
                continue;
            };
            for declaration in list.named_children(&mut cursor) {
                let Some(written) = declaration.child_by_field_name("type") else {
                    continue;
                };
                let at = written.start_byte();
                let given = if declaration.kind() == "variadic_parameter_declaration" {
                    Given::Variadic(written, at)
                } else {
                    Given::Type(written, at)
                };
                // The block of the body declares them.
                for name in fields(declaration, "name") {
                    self.add(name, content, range, range.0, given);
                }
            }
        }
    }

    /// `switch v := y.(type)`: `v` is `y`, and in a case of one type that type.
    fn switch(&mut self, node: Node<'t>, content: &str) {
        let (Some(alias), Some(value)) = (
            node.child_by_field_name("alias"),
            node.child_by_field_name("value"),
        ) else {
            return;
        };
        let Some(name) = listed(alias).first().copied() else {
            return;
        };
        // Each case declares the name anew.
        let mut cursor = node.walk();
        for case in node.named_children(&mut cursor) {
            if !matches!(case.kind(), "type_case" | "default_case") {
                continue;
            }
            let given = match fields(case, "type").as_slice() {
                // The name of the switch hides no type in front of its cases.
                [one] if node_text(*one, content) != "nil" => Given::Type(*one, node.start_byte()),
                _ => Given::Switched(value),
            };
            let range = (case.start_byte(), case.end_byte());
            self.add(name, content, range, range.0, given);
        }
    }

    /// The innermost declaration of `name` around the byte `at`.
    fn find(&self, name: &str, at: usize) -> Option<Declaration<'t>> {
        let declarations = self.by_name.get(name)?;
        let started = declarations.partition_point(|declaration| declaration.from <= at);
        declarations[..started]
            .iter()
            .rev()
            .find(|declaration| at < declaration.to)
            .copied()
    }
}

/// Reads the expressions of one file.
pub(crate) struct Receivers<'a, 't> {
    pub names: &'a GoNames,
    pub declared: &'a Declarations<'t>,
    pub content: &'a str,
}

fn with(mut expr: GoExpr, step: GoStep) -> Option<GoExpr> {
    if expr.steps.len() >= CHAIN_LIMIT {
        return None;
    }
    expr.steps.push(step);
    Some(expr)
}

impl<'t> Receivers<'_, 't> {
    /// The expression as it is stored; `None` when nothing is known of it.
    pub(crate) fn stored(&self, node: Node<'t>) -> Option<String> {
        let expr = self.expression(node, 0)?;
        let text = serde_json::to_string(&expr).ok()?;
        // The marks of the evidence start with ` #`.
        (text.len() <= TEXT_LIMIT && !text.contains(" #")).then_some(text)
    }

    /// The names of a `var` or `const` of the package, each with what it holds,
    /// which the spec `from` says.
    pub(crate) fn variables(&self, spec: Node<'t>, from: Node<'t>) -> Vec<(String, GoExpr)> {
        let names = names_of(spec);
        let written = from.child_by_field_name("type");
        let given = paired(&names, from.child_by_field_name("value"));
        given
            .into_iter()
            .filter_map(|(name, given)| {
                let value = match (written, given) {
                    (Some(written), _) => self.of_type(written, written.start_byte()),
                    (None, Given::Value(value, i)) => self.value(value, i, 0),
                    _ => None,
                };
                Some((node_text(name, self.content), value?))
            })
            .collect()
    }

    fn written(&self) -> Written<'_> {
        Written {
            names: self.names,
            content: self.content,
            parameters: &[],
        }
    }

    fn typed(written: GoType) -> Option<GoExpr> {
        (written != GoType::Unknown).then(|| GoExpr::of(GoStart::Type(written)))
    }

    fn of_type(&self, node: Node, at: usize) -> Option<GoExpr> {
        Self::typed(self.written().of(node, at))
    }

    /// The imports that `x` can be, when `node` is the name `x` of no local.
    fn package_name(&self, node: Node) -> Option<(String, Vec<String>)> {
        if node.kind() != "identifier" {
            return None;
        }
        let x = node_text(node, self.content);
        let paths = import_words(&self.names.imports_of(&x, node.start_byte()));
        (!paths.is_empty()).then_some((x, paths))
    }

    fn expression(&self, node: Node<'t>, depth: usize) -> Option<GoExpr> {
        if depth > CHAIN_LIMIT {
            return None;
        }
        let child = |field: &str| node.child_by_field_name(field);
        match node.kind() {
            "identifier" => {
                let name = node_text(node, self.content);
                if self.names.is_local(&name, node.start_byte()) {
                    self.local(&name, node.start_byte(), depth + 1)
                } else {
                    Some(GoExpr::of(GoStart::Package(name)))
                }
            }
            "parenthesized_expression" => self.expression(inner(node)?, depth + 1),
            "unary_expression" => {
                let operator = node_text(child("operator")?, self.content);
                let operand = self.expression(child("operand")?, depth + 1)?;
                match operator.as_str() {
                    "&" | "*" => Some(operand),
                    "<-" => with(operand, GoStep::Elem),
                    _ => None,
                }
            }
            "selector_expression" => {
                let operand = child("operand")?;
                let name = node_text(child("field")?, self.content);
                if let Some((x, paths)) = self.package_name(operand) {
                    return Some(GoExpr::of(GoStart::Qualified { x, paths, name }));
                }
                with(self.expression(operand, depth + 1)?, GoStep::Field(name))
            }
            "index_expression" => {
                with(self.expression(child("operand")?, depth + 1)?, GoStep::Elem)
            }
            "slice_expression" => self.expression(child("operand")?, depth + 1),
            "composite_literal" | "type_assertion_expression" => {
                let written = child("type")?;
                self.of_type(written, written.start_byte())
            }
            "func_literal" => {
                let results = self.written().results(node, node.start_byte());
                Self::typed(GoType::Func(results))
            }
            "call_expression" | "type_conversion_expression" => self.call(node, 0, depth),
            "interpreted_string_literal" | "raw_string_literal" => {
                Self::typed(GoType::builtin("string"))
            }
            _ => None,
        }
    }

    /// The value number `i` of what `node` gives.
    fn value(&self, node: Node<'t>, i: usize, depth: usize) -> Option<GoExpr> {
        if depth > CHAIN_LIMIT {
            return None;
        }
        match node.kind() {
            "call_expression" => self.call(node, i, depth),
            "parenthesized_expression" => self.value(inner(node)?, i, depth + 1),
            _ if i == 0 => self.expression(node, depth),
            // `v, ok := m[k]`, `y.(T)` and `<-ch`.
            "index_expression" | "type_assertion_expression" | "unary_expression" if i == 1 => {
                Self::typed(GoType::builtin("bool"))
            }
            _ => None,
        }
    }

    /// A call by a plain name, of a function or a conversion.
    fn named_call(&self, name: String, result: usize, generic: bool) -> Option<GoExpr> {
        let dots = self.names.dot_imports().map(str::to_string).collect();
        Some(GoExpr::of(GoStart::Call {
            name,
            dots,
            result,
            generic,
        }))
    }

    /// `x.name(..)`
    fn member_call(
        &self,
        selector: Node<'t>,
        result: usize,
        generic: bool,
        depth: usize,
    ) -> Option<GoExpr> {
        let operand = selector.child_by_field_name("operand")?;
        let name = node_text(selector.child_by_field_name("field")?, self.content);
        if let Some((x, paths)) = self.package_name(operand) {
            let start = GoStart::QualifiedCall {
                x,
                paths,
                name,
                result,
                generic,
            };
            return Some(GoExpr::of(start));
        }
        let operand = self.expression(operand, depth + 1)?;
        with(operand, GoStep::Method(name, result))
    }

    fn call(&self, node: Node<'t>, result: usize, depth: usize) -> Option<GoExpr> {
        if depth > CHAIN_LIMIT {
            return None;
        }
        // `f[A, B](x)` reads as a conversion to a generic type.
        if node.kind() == "type_conversion_expression" {
            let written = node.child_by_field_name("type")?;
            if written.kind() == "generic_type" {
                let named = written.child_by_field_name("type")?;
                if named.kind() == "type_identifier" {
                    return self.named_call(node_text(named, self.content), result, true);
                }
                // `x.f[A, B](..)` of an import.
                if let (Some(x), Some(name)) = (
                    named.child_by_field_name("package"),
                    named.child_by_field_name("name"),
                ) {
                    let x = node_text(x, self.content);
                    let paths = import_words(&self.names.imports_of(&x, named.start_byte()));
                    if !paths.is_empty() {
                        return Some(GoExpr::of(GoStart::QualifiedCall {
                            x,
                            paths,
                            name: node_text(name, self.content),
                            result,
                            generic: true,
                        }));
                    }
                }
            }
            return self.of_type(written, written.start_byte());
        }
        let function = node.child_by_field_name("function")?;
        let at = function.start_byte();
        match function.kind() {
            "identifier" => {
                let name = node_text(function, self.content);
                if self.names.is_local(&name, at) {
                    let held = self.local(&name, at, depth + 1)?;
                    return with(held, GoStep::Call(result));
                }
                let first = node.child_by_field_name("arguments").and_then(inner);
                match (name.as_str(), first) {
                    ("new" | "make", Some(written)) => self.of_type(written, at),
                    ("append", Some(list)) => self.expression(list, depth + 1),
                    _ => {
                        let generic = node.child_by_field_name("type_arguments").is_some();
                        self.named_call(name.clone(), result, generic)
                    }
                }
            }
            "selector_expression" => {
                let generic = node.child_by_field_name("type_arguments").is_some();
                self.member_call(function, result, generic, depth)
            }
            // `f[T](..)`
            "index_expression" => {
                let named = function.child_by_field_name("operand")?;
                match named.kind() {
                    "identifier" if !self.names.is_local(&node_text(named, self.content), at) => {
                        self.named_call(node_text(named, self.content), result, true)
                    }
                    "selector_expression" => self.member_call(named, result, true, depth),
                    _ => None,
                }
            }
            // `(*T)(x)` is a conversion.
            "parenthesized_expression" => {
                let held = inner(function)?;
                if held.kind() == "unary_expression" {
                    return self.of_type(held, at);
                }
                with(self.expression(held, depth + 1)?, GoStep::Call(result))
            }
            _ => with(self.expression(function, depth + 1)?, GoStep::Call(result)),
        }
    }

    fn local(&self, name: &str, at: usize, depth: usize) -> Option<GoExpr> {
        if depth > CHAIN_LIMIT {
            return None;
        }
        let declaration = self.declared.find(name, at)?;
        match declaration.given {
            Given::Type(written, at) => self.of_type(written, at),
            Given::Variadic(written, at) => {
                let element = self.written().of(written, at);
                Self::typed(GoType::Slice(Box::new(element)))
            }
            Given::Value(value, i) => self.value(value, i, depth + 1),
            Given::Range(over, i) => {
                let step = if i == 0 { GoStep::Key } else { GoStep::Elem };
                with(self.expression(over, depth + 1)?, step)
            }
            Given::Switched(value) => self.expression(value, depth + 1),
            Given::Nothing => None,
        }
    }
}
