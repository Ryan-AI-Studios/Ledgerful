//! What a Go file says of its types for the calls of the project (0877): what
//! a type, a function or a package variable declares, and the expression that a
//! method is called on. All types are as written in the file.

use super::common::node_text;
use super::names::{GoImport, GoNames};
use super::receivers::{Declarations, Receivers, says_what};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tree_sitter::Node;

/// `metadata` key of a Go declaration: a [`GoDecl`] as JSON.
pub(crate) const META_GO: &str = "go";

/// The levels of a written type that are read.
const TYPE_DEPTH: usize = 16;

/// A written type. A pointer is the type that it points to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum GoType {
    /// `T`, with the paths of the dot imports of its file.
    Name {
        name: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        dots: Vec<String>,
        /// Written with type arguments.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        generic: bool,
    },
    /// `x.T`, with the imports that `x` can be, `=path` for a written alias.
    Qualified {
        x: String,
        paths: Vec<String>,
        name: String,
        /// Written with type arguments, as `atomic.Pointer[T]`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        generic: bool,
    },
    /// A slice, an array or `...T`: its element.
    Slice(Box<GoType>),
    Map(Box<GoType>, Box<GoType>),
    Chan(Box<GoType>),
    /// A function: its results.
    Func(Vec<GoType>),
    Unknown,
}

impl GoType {
    pub(crate) fn builtin(name: &str) -> Self {
        Self::Name {
            name: name.to_string(),
            dots: Vec::new(),
            generic: false,
        }
    }
}

/// A fact that can name packages by the imports of its file.
pub(crate) trait GoFact: Clone + PartialEq {
    /// Calls `each` with every name `x` of an import and what `x` can be.
    fn packages(&mut self, each: &mut dyn FnMut(&mut String, &mut Vec<String>));
}

impl GoFact for GoType {
    fn packages(&mut self, each: &mut dyn FnMut(&mut String, &mut Vec<String>)) {
        match self {
            Self::Qualified { x, paths, .. } => each(x, paths),
            Self::Slice(of) | Self::Chan(of) => of.packages(each),
            Self::Map(key, of) => {
                key.packages(each);
                of.packages(each);
            }
            Self::Func(results) => results.packages(each),
            Self::Name { .. } | Self::Unknown => {}
        }
    }
}

impl GoFact for Vec<GoType> {
    fn packages(&mut self, each: &mut dyn FnMut(&mut String, &mut Vec<String>)) {
        for written in self {
            written.packages(each);
        }
    }
}

impl GoFact for GoExpr {
    fn packages(&mut self, each: &mut dyn FnMut(&mut String, &mut Vec<String>)) {
        match &mut self.start {
            GoStart::Type(written) => written.packages(each),
            GoStart::Qualified { x, paths, .. } | GoStart::QualifiedCall { x, paths, .. } => {
                each(x, paths);
            }
            GoStart::Package(_) | GoStart::Call { .. } => {}
        }
    }
}

impl GoFact for GoDecl {
    fn packages(&mut self, each: &mut dyn FnMut(&mut String, &mut Vec<String>)) {
        match self {
            Self::Struct { fields, embedded } => {
                for (_, written) in fields {
                    written.packages(each);
                }
                embedded.packages(each);
            }
            Self::Interface { embedded } => embedded.packages(each),
            Self::Named(written) | Self::Alias(written) => written.packages(each),
            Self::Func { results, .. } => results.packages(each),
            Self::Var(value) => value.packages(each),
        }
    }
}

/// The expression that a method is called on, as far as the file alone can
/// tell: where it starts and what is done with that.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GoExpr {
    pub start: GoStart,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<GoStep>,
}

impl GoExpr {
    pub(crate) fn of(start: GoStart) -> Self {
        Self {
            start,
            steps: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum GoStart {
    /// A written type.
    Type(GoType),
    /// A name of the package.
    Package(String),
    /// `x.name` where `x` can be an import.
    Qualified {
        x: String,
        paths: Vec<String>,
        name: String,
    },
    /// `name(..)`, a function or a conversion: its result number `result`.
    Call {
        name: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        dots: Vec<String>,
        result: usize,
        /// Written with type arguments.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        generic: bool,
    },
    /// `x.name(..)` where `x` can be an import.
    QualifiedCall {
        x: String,
        paths: Vec<String>,
        name: String,
        result: usize,
        /// Written with type arguments, as `x.name[T](..)`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        generic: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum GoStep {
    /// `.name`
    Field(String),
    /// `.name(..)`: its result of this number.
    Method(String, usize),
    /// An index, a receive or the second name of a `range`.
    Elem,
    /// The first name of a `range`.
    Key,
    /// A call of a function value: its result of this number.
    Call(usize),
}

/// What a declaration with a symbol row says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum GoDecl {
    Struct {
        fields: Vec<(String, GoType)>,
        embedded: Vec<GoType>,
    },
    Interface {
        embedded: Vec<GoType>,
    },
    /// `type A B`: `B`.
    Named(GoType),
    /// `type A = B`: `B` (0879).
    Alias(GoType),
    /// A function or a method, `interface` for one of an interface.
    Func {
        results: Vec<GoType>,
        #[serde(default)]
        interface: bool,
    },
    /// A package variable: its written type, or what it is given.
    Var(GoExpr),
}

/// Where a type is written.
pub(crate) struct Written<'a> {
    pub names: &'a GoNames,
    pub content: &'a str,
    /// The names of the type parameters around it.
    pub parameters: &'a [String],
}

/// The imports as they are stored.
pub(crate) fn import_words(imports: &[&GoImport]) -> Vec<String> {
    imports
        .iter()
        .map(|import| match import.alias {
            Some(_) => format!("={}", import.path),
            None => import.path.clone(),
        })
        .collect()
}

/// The first child that is no comment.
pub(crate) fn inner(node: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find(|child| child.kind() != "comment")
}

impl Written<'_> {
    /// The type that `node` writes, also where an expression stands for a type,
    /// as in `new(T)`. `at` is where its names are looked up.
    pub(crate) fn of(&self, node: Node, at: usize) -> GoType {
        self.read(node, at, 0)
    }

    fn name(&self, name: String, at: usize) -> GoType {
        // A type parameter, or a type that a function declares.
        if name.is_empty() || self.parameters.contains(&name) || self.names.is_local(&name, at) {
            return GoType::Unknown;
        }
        let dots = self.names.dot_imports().map(str::to_string).collect();
        GoType::Name {
            name,
            dots,
            generic: false,
        }
    }

    fn qualified(&self, x: Option<Node>, name: Option<Node>) -> GoType {
        let (Some(x), Some(name)) = (x, name) else {
            return GoType::Unknown;
        };
        let x = node_text(x, self.content);
        // A variable of the name does not hide the package in a type.
        let paths = import_words(&self.names.imports_named(&x));
        if paths.is_empty() {
            return GoType::Unknown;
        }
        GoType::Qualified {
            paths,
            name: node_text(name, self.content),
            x,
            generic: false,
        }
    }

    fn read(&self, node: Node, at: usize, depth: usize) -> GoType {
        if depth > TYPE_DEPTH {
            return GoType::Unknown;
        }
        let child = |field: &str| match node.child_by_field_name(field) {
            Some(found) => self.read(found, at, depth + 1),
            None => GoType::Unknown,
        };
        let first = || match inner(node) {
            Some(found) => self.read(found, at, depth + 1),
            None => GoType::Unknown,
        };
        match node.kind() {
            "type_identifier" | "identifier" => self.name(node_text(node, self.content), at),
            "qualified_type" => self.qualified(
                node.child_by_field_name("package"),
                node.child_by_field_name("name"),
            ),
            "selector_expression" => self.qualified(
                node.child_by_field_name("operand")
                    .filter(|x| x.kind() == "identifier"),
                node.child_by_field_name("field"),
            ),
            "pointer_type" | "parenthesized_type" | "parenthesized_expression" => first(),
            "unary_expression" => child("operand"),
            "generic_type" => with_arguments(child("type")),
            "index_expression" => with_arguments(child("operand")),
            "slice_type" | "array_type" | "implicit_length_array_type" => {
                GoType::Slice(Box::new(child("element")))
            }
            "map_type" => GoType::Map(Box::new(child("key")), Box::new(child("value"))),
            "channel_type" => GoType::Chan(Box::new(child("value"))),
            "function_type" => GoType::Func(self.results(node, at)),
            _ => GoType::Unknown,
        }
    }

    /// The result types of a function, a method or a function type, in order.
    pub(crate) fn results(&self, function: Node, at: usize) -> Vec<GoType> {
        let Some(result) = function.child_by_field_name("result") else {
            return Vec::new();
        };
        if result.kind() != "parameter_list" {
            return vec![self.read(result, at, 1)];
        }
        let mut found = Vec::new();
        let mut cursor = result.walk();
        for declaration in result.named_children(&mut cursor) {
            let Some(written) = declaration.child_by_field_name("type") else {
                continue;
            };
            let written = self.read(written, at, 1);
            let mut inner = declaration.walk();
            let names = declaration
                .children_by_field_name("name", &mut inner)
                .filter(Node::is_named)
                .count();
            for _ in 0..names.max(1) {
                found.push(written.clone());
            }
        }
        found
    }

    fn struct_of(&self, node: Node) -> GoDecl {
        let mut fields = Vec::new();
        let mut embedded = Vec::new();
        let mut cursor = node.walk();
        let lists = node
            .named_children(&mut cursor)
            .filter(|child| child.kind() == "field_declaration_list");
        for list in lists {
            let mut inside = list.walk();
            for field in list.named_children(&mut inside) {
                if field.kind() != "field_declaration" {
                    continue;
                }
                let Some(written) = field.child_by_field_name("type") else {
                    continue;
                };
                let written = self.of(written, written.start_byte());
                let mut names = field.walk();
                let before = fields.len();
                for name in field.children_by_field_name("name", &mut names) {
                    if name.is_named() {
                        fields.push((node_text(name, self.content), written.clone()));
                    }
                }
                if fields.len() == before {
                    embedded.push(written);
                }
            }
        }
        GoDecl::Struct { fields, embedded }
    }

    fn interface_of(&self, node: Node) -> GoDecl {
        let mut embedded = Vec::new();
        let mut cursor = node.walk();
        for element in node.named_children(&mut cursor) {
            // `a | b` and `~a` are constraints, which embed nothing.
            if element.kind() != "type_elem" || element.named_child_count() != 1 {
                continue;
            }
            if let Some(written) = inner(element)
                && written.kind() != "negated_type"
            {
                embedded.push(self.of(written, written.start_byte()));
            }
        }
        GoDecl::Interface { embedded }
    }
}

/// `written` with type arguments.
fn with_arguments(mut written: GoType) -> GoType {
    if let GoType::Name { generic, .. } | GoType::Qualified { generic, .. } = &mut written {
        *generic = true;
    }
    written
}

/// The names of the type parameters of a type, a function, or the receiver of a
/// method.
pub(crate) fn type_parameters(node: Node, content: &str) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(list) = node.child_by_field_name("type_parameters") {
        let mut cursor = list.walk();
        for declaration in list.named_children(&mut cursor) {
            let mut inside = declaration.walk();
            for name in declaration.children_by_field_name("name", &mut inside) {
                if name.is_named() {
                    names.push(node_text(name, content));
                }
            }
        }
    }
    if let Some(receiver) = node.child_by_field_name("receiver") {
        names.extend(receiver_arguments(receiver, content));
    }
    names
}

/// `T` of `func (s *Stack[T]) Push()`.
pub(crate) fn receiver_arguments(receiver: Node, content: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut cursor = receiver.walk();
    for declaration in receiver.named_children(&mut cursor) {
        let mut written = declaration.child_by_field_name("type");
        if let Some(pointer) = written.filter(|t| t.kind() == "pointer_type") {
            written = inner(pointer);
        }
        let Some(arguments) = written.and_then(|t| t.child_by_field_name("type_arguments")) else {
            continue;
        };
        let mut inside = arguments.walk();
        for argument in arguments.named_children(&mut inside) {
            let name = inner(argument).unwrap_or(argument);
            names.push(node_text(name, content));
        }
    }
    names
}

/// The facts of the declarations of a file that have a symbol row, as JSON, by
/// the start byte and the name of the row.
pub(crate) fn declared(root: Node, content: &str) -> HashMap<(usize, String), String> {
    let names = GoNames::imports_only(root, content);
    let none = Declarations::default();
    let mut found = HashMap::new();
    let mut add = |node: Node, name: String, facts: GoDecl| {
        if let Ok(json) = serde_json::to_string(&facts) {
            found.insert((node.start_byte(), name), json);
        }
    };
    let name_of = |node: Node| {
        node.child_by_field_name("name")
            .map(|name| node_text(name, content))
            .unwrap_or_default()
    };
    let mut cursor = root.walk();
    for declaration in root.named_children(&mut cursor) {
        match declaration.kind() {
            "function_declaration" | "method_declaration" => {
                let parameters = type_parameters(declaration, content);
                let written = Written {
                    names: &names,
                    content,
                    parameters: &parameters,
                };
                let results = written.results(declaration, declaration.start_byte());
                if !results.is_empty() {
                    let facts = GoDecl::Func {
                        results,
                        interface: false,
                    };
                    add(declaration, name_of(declaration), facts);
                }
            }
            "type_declaration" => {
                let mut inside = declaration.walk();
                for spec in declaration.named_children(&mut inside) {
                    let Some(written_as) = spec.child_by_field_name("type") else {
                        continue;
                    };
                    let parameters = type_parameters(spec, content);
                    let written = Written {
                        names: &names,
                        content,
                        parameters: &parameters,
                    };
                    if spec.kind() == "type_alias" {
                        let target = written.of(written_as, written_as.start_byte());
                        add(spec, name_of(spec), GoDecl::Alias(target));
                        continue;
                    }
                    if spec.kind() != "type_spec" {
                        continue;
                    }
                    let facts = match written_as.kind() {
                        "struct_type" => written.struct_of(written_as),
                        "interface_type" => written.interface_of(written_as),
                        _ => GoDecl::Named(written.of(written_as, written_as.start_byte())),
                    };
                    add(spec, name_of(spec), facts);
                    if written_as.kind() != "interface_type" {
                        continue;
                    }
                    let mut methods = written_as.walk();
                    for method in written_as.named_children(&mut methods) {
                        if method.kind() != "method_elem" {
                            continue;
                        }
                        let facts = GoDecl::Func {
                            results: written.results(method, method.start_byte()),
                            interface: true,
                        };
                        add(method, name_of(method), facts);
                    }
                }
            }
            "var_declaration" | "const_declaration" => {
                let mut inside = declaration.walk();
                let mut specs: Vec<Node> = Vec::new();
                for child in declaration.named_children(&mut inside) {
                    // `var ( .. )` holds its specs in a list, `const ( .. )` not.
                    if child.kind() == "var_spec_list" {
                        let mut listed = child.walk();
                        specs.extend(child.named_children(&mut listed));
                    } else {
                        specs.push(child);
                    }
                }
                let mut last = None;
                for spec in specs {
                    if !matches!(spec.kind(), "var_spec" | "const_spec") {
                        continue;
                    }
                    let from = says_what(spec, &mut last);
                    let receivers = Receivers {
                        names: &names,
                        declared: &none,
                        content,
                    };
                    for (name, value) in receivers.variables(spec, from) {
                        add(spec, name, GoDecl::Var(value));
                    }
                }
            }
            _ => {}
        }
    }
    found
}
