//! What a Java file says for the calls of the project (0870): for each call
//! what stands in front of it, for each type its supertypes and members, and
//! the package and imports of the file.

use super::common::{field_text, has_literal_modifier, node_text};
use crate::index::bindings::FileBinding;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;

/// `metadata` key of a Java type: a [`JavaType`] as JSON.
pub(crate) const META_JAVA: &str = "java";

/// Names of the binding rows of a Java file. No Java name has a `#`.
pub(crate) const PACKAGE_BINDING: &str = "#java.package";
pub(crate) const IMPORT_BINDING: &str = "#java.import.";
pub(crate) const STATIC_BINDING: &str = "#java.static.";
pub(crate) const STAR_BINDING: &str = "#java.star";
pub(crate) const STATIC_STAR_BINDING: &str = "#java.staticstar";

/// One call, as far as the file alone can tell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct JavaCall {
    /// The qualified names of the types around the call, the innermost first.
    pub within: Vec<String>,
    /// The name of the method that is called.
    pub name: String,
    pub args: usize,
    pub target: JavaTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum JavaTarget {
    /// `name()`
    Plain,
    /// `this.name()`
    This,
    /// `super.name()`
    Super,
    /// `Outer.this.name()`
    OuterThis(String),
    /// `Outer.super.name()` or `Interface.super.name()`
    QualifiedSuper(String),
    /// `x.name()` where the type of the variable `x` is written: that type.
    Written(String),
    /// `a.name()` or `a.b.name()` where `a` is no variable of a method: a field
    /// or a type.
    Name(String),
    /// `this.f.name()`
    Field(String),
    /// `new X()`: `X` as written.
    New(String),
    /// Nothing says what the receiver is.
    Unknown,
}

/// What a type declares, as far as a call needs it. All type names are as they
/// are written in the file of the type.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct JavaType {
    #[serde(default)]
    pub interface: bool,
    #[serde(default)]
    pub enumeration: bool,
    /// The written superclass of a class; empty without one.
    #[serde(default)]
    pub extends: String,
    /// The interfaces of a class, or those that an interface extends.
    #[serde(default)]
    pub implements: Vec<String>,
    /// Name of a method to the numbers of arguments that it takes, such as
    /// `0,2+`.
    #[serde(default)]
    pub methods: BTreeMap<String, String>,
    /// The methods that a subtype does not inherit: private ones, and static
    /// ones of an interface.
    #[serde(default)]
    pub own_only: BTreeSet<String>,
    /// Name of a field to its written type; empty when that says nothing.
    #[serde(default)]
    pub fields: BTreeMap<String, String>,
    /// The private fields, which a subtype does not inherit.
    #[serde(default)]
    pub own_fields: BTreeSet<String>,
    /// A private nested type, which a subtype of the outer one does not inherit.
    #[serde(default)]
    pub private: bool,
    /// Methods that the compiler writes: the accessors of a record.
    #[serde(default)]
    pub generated: BTreeSet<String>,
    /// An annotation of Lombok writes members that the file does not show.
    #[serde(default)]
    pub open: bool,
}

/// The nodes of a written type, without annotations and type arguments, joined
/// with `.`; empty for a primitive, an array and `var`.
pub(crate) fn written_type(node: Node, content: &str) -> String {
    let mut segments: Vec<String> = Vec::new();
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        match current.kind() {
            "type_identifier" | "identifier" => segments.push(node_text(current, content)),
            "scoped_type_identifier" | "generic_type" | "annotated_type" => {
                let mut cursor = current.walk();
                let children: Vec<Node> = current.named_children(&mut cursor).collect();
                stack.extend(children.into_iter().rev());
            }
            "type_arguments" | "annotation" | "marker_annotation" => {}
            _ => return String::new(),
        }
    }
    let written = segments.join(".");
    if written == "var" {
        String::new()
    } else {
        written
    }
}

/// The names of the type parameters that `node` declares.
pub(crate) fn type_parameters(node: Node, content: &str) -> Vec<String> {
    let Some(list) = node.child_by_field_name("type_parameters") else {
        return Vec::new();
    };
    let mut names = Vec::new();
    let mut cursor = list.walk();
    for parameter in list.named_children(&mut cursor) {
        let mut inner = parameter.walk();
        let name = parameter
            .named_children(&mut inner)
            .find(|child| child.kind() == "type_identifier");
        names.extend(name.map(|name| node_text(name, content)));
    }
    names
}

/// The types of the list in `superclass`, `super_interfaces` or
/// `extends_interfaces`.
fn listed_types(node: Node, content: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "type_list" {
            let mut inner = child.walk();
            found.extend(
                child
                    .named_children(&mut inner)
                    .map(|t| written_type(t, content)),
            );
        } else {
            found.push(written_type(child, content));
        }
    }
    found.retain(|name| !name.is_empty());
    found
}

/// The number of parameters, with `+` when the last takes any number.
fn arity(method: Node) -> String {
    let Some(parameters) = method.child_by_field_name("parameters") else {
        return "0".to_string();
    };
    let mut count = 0usize;
    let mut any = false;
    let mut cursor = parameters.walk();
    for child in parameters.named_children(&mut cursor) {
        match child.kind() {
            "formal_parameter" => count += 1,
            "spread_parameter" => any = true,
            _ => {}
        }
    }
    if any {
        format!("{count}+")
    } else {
        count.to_string()
    }
}

/// Whether an overload of `arities` takes `args` arguments.
pub(crate) fn takes(arities: &str, args: usize) -> bool {
    arities.split(',').any(|one| match one.strip_suffix('+') {
        Some(least) => least.parse::<usize>().is_ok_and(|least| args >= least),
        None => one.parse::<usize>() == Ok(args),
    })
}

fn has_lombok(node: Node, content: &str) -> bool {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| child.kind() == "modifiers")
        .any(|modifiers| {
            let mut inner = modifiers.walk();
            modifiers.named_children(&mut inner).any(|annotation| {
                let name = field_text(annotation, "name", content);
                matches!(
                    name.rsplit('.').next().unwrap_or_default(),
                    "Data" | "Value" | "Getter" | "Setter" | "Builder" | "SuperBuilder" | "With"
                )
            })
        })
}

/// What the type `node` declares. `above` holds the nodes above it.
pub(crate) fn type_facts<'t>(node: Node<'t>, above: &[Node<'t>], content: &str) -> JavaType {
    let mut facts = JavaType {
        interface: matches!(
            node.kind(),
            "interface_declaration" | "annotation_type_declaration"
        ),
        enumeration: node.kind() == "enum_declaration",
        open: has_lombok(node, content),
        private: has_literal_modifier(node, "private"),
        ..JavaType::default()
    };
    let parameters: Vec<String> = above
        .iter()
        .chain(std::iter::once(&node))
        .flat_map(|n| type_parameters(*n, content))
        .collect();
    let field_type = |written: String| {
        let first = written.split('.').next().unwrap_or_default();
        if parameters.iter().any(|p| p == first) {
            String::new()
        } else {
            written
        }
    };
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "superclass" => {
                // A superclass that cannot be read is still one.
                facts.extends = listed_types(child, content)
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| "?".to_string());
            }
            "super_interfaces" | "extends_interfaces" => {
                facts.implements = listed_types(child, content);
            }
            _ => {}
        }
    }
    if node.kind() == "record_declaration"
        && let Some(components) = node.child_by_field_name("parameters")
    {
        let mut cursor = components.walk();
        for component in components.named_children(&mut cursor) {
            let name = field_text(component, "name", content);
            if name.is_empty() {
                continue;
            }
            let written = component
                .child_by_field_name("type")
                .map(|t| written_type(t, content))
                .unwrap_or_default();
            facts.generated.insert(name.clone());
            facts.fields.insert(name, field_type(written));
        }
    }
    let mut members = Vec::new();
    if let Some(body) = node.child_by_field_name("body") {
        let mut cursor = body.walk();
        for child in body.named_children(&mut cursor) {
            if child.kind() == "enum_body_declarations" {
                let mut inner = child.walk();
                members.extend(child.named_children(&mut inner));
            } else {
                members.push(child);
            }
        }
    }
    let mut inherited = BTreeSet::new();
    for member in members {
        match member.kind() {
            "method_declaration" => {
                let name = field_text(member, "name", content);
                if name.is_empty() {
                    continue;
                }
                let private = has_literal_modifier(member, "private")
                    || (facts.interface && has_literal_modifier(member, "static"));
                if !private {
                    inherited.insert(name.clone());
                }
                let takes = arity(member);
                facts
                    .methods
                    .entry(name)
                    .and_modify(|all| {
                        all.push(',');
                        all.push_str(&takes);
                    })
                    .or_insert(takes);
            }
            "field_declaration" | "constant_declaration" => {
                facts.open |= has_lombok(member, content);
                let written = member
                    .child_by_field_name("type")
                    .map(|t| written_type(t, content))
                    .unwrap_or_default();
                let mut cursor = member.walk();
                for declarator in member.children_by_field_name("declarator", &mut cursor) {
                    let name = field_text(declarator, "name", content);
                    let array = declarator.child_by_field_name("dimensions").is_some();
                    let written = if array {
                        String::new()
                    } else {
                        field_type(written.clone())
                    };
                    if has_literal_modifier(member, "private") {
                        facts.own_fields.insert(name.clone());
                    }
                    facts.fields.insert(name, written);
                }
            }
            "enum_constant" => {
                facts.fields.insert(
                    field_text(member, "name", content),
                    field_text(node, "name", content),
                );
            }
            _ => {}
        }
    }
    facts.own_only = facts
        .methods
        .keys()
        .filter(|name| !inherited.contains(*name))
        .cloned()
        .collect();
    facts
}

/// The next word or `;`, `.` or `*` of `rest`, without comments.
fn token<'a>(rest: &mut &'a str) -> &'a str {
    loop {
        *rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        if let Some(comment) = rest.strip_prefix("//") {
            *rest = comment.split_once('\n').map_or("", |(_, after)| after);
        } else if let Some(comment) = rest.strip_prefix("/*") {
            *rest = comment.split_once("*/").map_or("", |(_, after)| after);
        } else {
            break;
        }
    }
    let word = rest
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(rest.len());
    let length = if word == 0 {
        rest.chars().next().map_or(0, char::len_utf8)
    } else {
        word
    };
    let (found, after) = rest.split_at(length);
    *rest = after;
    found
}

/// The package and the imports of a Java file. They stand before the first
/// type, so the text is read and not parsed once more.
pub(crate) fn java_bindings(content: &str) -> Vec<FileBinding> {
    let mut rows: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut rest = content;
    loop {
        let keyword = token(&mut rest);
        if keyword == ";" {
            continue;
        }
        if keyword != "package" && keyword != "import" {
            break;
        }
        let mut word = token(&mut rest);
        let fixed = keyword == "import" && word == "static";
        if fixed {
            word = token(&mut rest);
        }
        let mut name = String::new();
        while !word.is_empty() && word != ";" {
            name.push_str(word);
            word = token(&mut rest);
        }
        let (key, value) = if keyword == "package" {
            (PACKAGE_BINDING.to_string(), name.as_str())
        } else if let Some(owner) = name.strip_suffix(".*") {
            let key = if fixed {
                STATIC_STAR_BINDING
            } else {
                STAR_BINDING
            };
            (key.to_string(), owner)
        } else {
            let prefix = if fixed {
                STATIC_BINDING
            } else {
                IMPORT_BINDING
            };
            let last = name.rsplit('.').next().unwrap_or_default();
            (format!("{prefix}{last}"), name.as_str())
        };
        rows.entry(key).or_default().insert(value.to_string());
    }
    rows.into_iter()
        .map(|(bound_name, values)| FileBinding {
            bound_name,
            source_path: values.into_iter().collect::<Vec<_>>().join("\n"),
            binding_kind: "java_name".to_string(),
            is_enumerable: false,
            is_local: false,
        })
        .collect()
}
