//! The functions that an attribute names (0807), such as
//! `#[serde(default = "f")]` and `#[arg(value_parser = f)]`. The derived code
//! calls them, and nothing else in the file may.
//!
//! The grammar gives the inside of an attribute as loose tokens. Only the keys
//! below are read, and only a plain path: in doubt there is no name.

use tree_sitter::Node;

/// A path that an attribute gives for a function, as `a::b`, and its first byte.
#[derive(Debug)]
pub(super) struct Named {
    pub(super) path: String,
    pub(super) at: usize,
}

/// The keys of serde whose string is the path of a function.
const SERDE_FUNCTIONS: &[&str] = &[
    "default",
    "skip_serializing_if",
    "serialize_with",
    "deserialize_with",
    "getter",
];

/// The keys of clap whose value is an expression that can name a function.
const CLAP_EXPRESSIONS: &[&str] = &[
    "value_parser",
    "default_value_t",
    "default_values_t",
    "default_value_os_t",
    "default_values_os_t",
    "action",
];

/// Types of the standard library. A project can add only trait methods to them,
/// so `Vec::new` is never surely a function of the project.
const STD_TYPES: &[&str] = &[
    "BTreeMap", "BTreeSet", "Box", "HashMap", "HashSet", "Option", "PathBuf", "String", "Vec",
    "VecDeque", "bool", "char", "f32", "f64", "i128", "i16", "i32", "i64", "i8", "isize", "str",
    "u128", "u16", "u32", "u64", "u8", "usize",
];

/// The attributes that are read.
#[derive(Debug, Clone, Copy)]
enum Reader {
    Serde,
    Clap,
    /// Holds other attributes behind its condition.
    CfgAttr,
}

impl Reader {
    fn of(name: &str) -> Option<Self> {
        match name {
            "serde" => Some(Self::Serde),
            "arg" | "clap" => Some(Self::Clap),
            "cfg_attr" => Some(Self::CfgAttr),
            _ => None,
        }
    }
}

/// What the `attribute_item` names, in the order of the text.
pub(super) fn named_by_attribute(item: Node<'_>, content: &str) -> Vec<Named> {
    let mut found = Vec::new();
    let mut cursor = item.walk();
    let attribute = item
        .named_children(&mut cursor)
        .find(|child| child.kind() == "attribute");
    let Some(attribute) = attribute else {
        return found;
    };
    let reader = attribute
        .named_child(0)
        .and_then(|name| Reader::of(text(name, content)));
    let (Some(reader), Some(arguments)) = (reader, attribute.child_by_field_name("arguments"))
    else {
        return found;
    };
    // A stack, as `cfg_attr` can hold `cfg_attr` to any depth.
    let mut open = vec![(reader, arguments)];
    while let Some((reader, tree)) = open.pop() {
        let mut cursor = tree.walk();
        let tokens: Vec<Node<'_>> = tree
            .children(&mut cursor)
            .filter(|token| !token.is_extra())
            .collect();
        // Without the brackets around them.
        let inside = tokens
            .get(1..tokens.len().saturating_sub(1))
            .unwrap_or_default();
        for (i, group) in inside.split(|token| token.kind() == ",").enumerate() {
            match reader {
                // The first group is the condition.
                Reader::CfgAttr if i > 0 => open.extend(nested(group, content)),
                Reader::CfgAttr => {}
                Reader::Serde => serde_names(group, content, &mut found),
                Reader::Clap => clap_names(group, content, &mut found),
            }
        }
    }
    found.sort_by_key(|named| named.at);
    found
}

/// `name(..)` behind the condition of a `cfg_attr`.
fn nested<'t>(group: &[Node<'t>], content: &str) -> Option<(Reader, Node<'t>)> {
    let [name, tree] = group else {
        return None;
    };
    let reader = Reader::of(text(*name, content))?;
    (tree.kind() == "token_tree").then_some((reader, *tree))
}

/// `key = "path"` of serde.
fn serde_names(group: &[Node<'_>], content: &str, found: &mut Vec<Named>) {
    let [key, equals, value] = group else {
        return;
    };
    if text(*equals, content) != "="
        || !matches!(value.kind(), "string_literal" | "raw_string_literal")
    {
        return;
    }
    let Some(path) = string_path(text(*value, content)) else {
        return;
    };
    let at = value.start_byte();
    let key = text(*key, content);
    if key == "with" {
        // A module with both functions.
        for name in ["serialize", "deserialize"] {
            push(found, format!("{path}::{name}"), at);
        }
    } else if SERDE_FUNCTIONS.contains(&key) {
        push(found, path.to_string(), at);
    }
}

/// `key = path` or `key = path(..)` of clap.
fn clap_names(group: &[Node<'_>], content: &str, found: &mut Vec<Named>) {
    let [key, equals, value @ ..] = group else {
        return;
    };
    if !CLAP_EXPRESSIONS.contains(&text(*key, content)) || text(*equals, content) != "=" {
        return;
    }
    let (Some(first), Some(path)) = (value.first(), expression_path(value, content)) else {
        return;
    };
    push(found, path, first.start_byte());
}

/// The path that is the whole of the expression, or that the expression starts
/// by calling. `None` for a macro, a closure, a literal or a method.
fn expression_path(tokens: &[Node<'_>], content: &str) -> Option<String> {
    let mut path = segment(tokens, 0, content)?.to_string();
    let mut at = 1;
    while tokens
        .get(at)
        .is_some_and(|token| text(*token, content) == "::")
    {
        path.push_str("::");
        path.push_str(segment(tokens, at + 1, content)?);
        at += 2;
    }
    tokens
        .get(at)
        .is_none_or(|next| next.kind() == "token_tree" && text(*next, content).starts_with('('))
        .then_some(path)
}

/// The token at `at` when it is one part of a path.
fn segment<'c>(tokens: &[Node<'_>], at: usize, content: &'c str) -> Option<&'c str> {
    let part = text(*tokens.get(at)?, content);
    is_name(part).then_some(part)
}

/// The path in a string literal; `None` when the text is anything else.
fn string_path(literal: &str) -> Option<&str> {
    let quoted = literal.strip_prefix('r').unwrap_or(literal);
    let path = quoted
        .trim_matches('#')
        .strip_prefix('"')?
        .strip_suffix('"')?;
    path.split("::").all(is_name).then_some(path)
}

fn is_name(text: &str) -> bool {
    text != "_"
        && text.starts_with(|c: char| c.is_alphabetic() || c == '_')
        && text.chars().all(|c| c.is_alphanumeric() || c == '_')
}

fn push(found: &mut Vec<Named>, path: String, at: usize) {
    let std = path
        .split_once("::")
        .is_some_and(|(first, _)| STD_TYPES.contains(&first));
    if !std {
        found.push(Named { path, at });
    }
}

fn text<'c>(node: Node<'_>, content: &'c str) -> &'c str {
    node.utf8_text(content.as_bytes()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use crate::index::languages::rust::extract_calls;
    use std::path::Path;

    /// The paths that the attributes of `content` hand over, in order.
    fn named(content: &str) -> Vec<String> {
        extract_calls(Path::new("a.rs"), content, &[])
            .unwrap()
            .into_iter()
            .filter_map(|edge| edge.evidence.strip_prefix("value:").map(str::to_string))
            .collect()
    }

    /// 0807: each key, on containers, variants and fields.
    #[test]
    fn a_function_that_an_attribute_names_is_read() {
        for (content, expected) in [
            ("#[serde(default = \"f\")] struct S { a: u8 }", &["f"][..]),
            (
                "struct S { #[serde(default = \"limits::size\", skip_serializing_if = \"is_small\")] a: u8 }",
                &["limits::size", "is_small"],
            ),
            (
                "struct S { #[serde(rename = \"x\", serialize_with = \"w\")] a: u8, #[serde(deserialize_with = \"crate::r\")] b: u8 }",
                &["w", "crate::r"],
            ),
            (
                "enum E { #[serde(deserialize_with = \"read\")] A(u8), B }",
                &["read"],
            ),
            (
                "struct S(#[serde(getter = \"Self::get\")] pub u8);",
                &["Self::get"],
            ),
            (
                "struct S { #[serde(with = \"m\")] a: u8 }",
                &["m::serialize", "m::deserialize"],
            ),
            (
                "struct S { #[serde(default = r\"f\")] a: u8, #[serde(default = r#\"g\"#)] b: u8 }",
                &["f", "g"],
            ),
            (
                "struct S { #[cfg_attr(feature = \"x\", serde(default = \"f\"), arg(value_parser = g))] a: u8 }",
                &["f", "g"],
            ),
            (
                "#[cfg_attr(unix, cfg_attr(test, serde(default = \"f\")))] struct S;",
                &["f"],
            ),
            (
                "struct A { #[arg(long, value_parser = parse_level)] a: u8, #[clap(value_parser = m::parse, long)] b: u8 }",
                &["parse_level", "m::parse"],
            ),
            (
                "struct A { #[arg(default_value_t = jobs())] a: u8, #[arg(default_values_t = Config::all())] b: u8 }",
                &["jobs", "Config::all"],
            ),
            (
                "struct A { #[arg(default_value_os_t = home().join(\"a\"), action = act)] a: u8 }",
                &["home", "act"],
            ),
            (
                "struct A {\n    #[arg(\n        long, // why\n        value_parser = /* this */ parse,\n    )]\n    a: u8,\n}",
                &["parse"],
            ),
            (
                "fn run() { struct S { #[serde(default = \"f\")] a: u8 } }",
                &["f"],
            ),
        ] {
            assert_eq!(named(content), expected, "{content}");
        }
    }

    #[test]
    fn an_attribute_that_names_no_function_gives_nothing() {
        for attribute in [
            "serde(rename = \"f\")",
            "serde(default)",
            "serde(default = \"Vec::new\")",
            "serde(skip_serializing_if = \"Option::is_none\")",
            "serde(default = \"::other::f\")",
            "serde(default = \"a b\")",
            "serde(default = \"Vec::<u8>::new\")",
            "serde(default = \"\")",
            "serde(bound(serialize = \"T: Trait\"))",
            "other(default = \"f\")",
            "doc = \"f\"",
            "arg(help = \"f\", long = \"g\")",
            "arg(value_parser = clap::value_parser!(u16))",
            "arg(value_parser([\"a\"]))",
            "arg(value_parser = [\"a\", \"b\"])",
            "arg(value_parser = |s: &str| parse(s))",
            "arg(default_value_t = 8, default_values_t = vec![f()])",
            "arg(default_value_t = settings.jobs)",
            "arg(default_value_t = String::from(\"a\"))",
            "arg(requires_if(\"a\", \"f\"))",
            "cfg_attr(f, derive(Debug))",
            "cfg_attr(serde(default = \"f\"))",
        ] {
            // The field behind it shows that attributes are read.
            let content =
                format!("struct S {{ #[{attribute}] a: u8, #[serde(default = \"z\")] b: u8 }}");
            assert_eq!(named(&content), ["z"], "{content}");
        }
    }

    #[test]
    fn a_path_of_self_knows_its_type() {
        let content = "#[serde(default = \"Self::zero\")]\nstruct S {\n    #[arg(value_parser = Self::parse)]\n    a: u8,\n}";
        let edges = extract_calls(Path::new("a.rs"), content, &[]).unwrap();
        let seen: Vec<_> = edges
            .iter()
            .map(|e| (e.callee_name.as_str(), e.self_type.as_deref(), e.at))
            .collect();
        assert_eq!(
            seen,
            [
                ("Self.zero", Some("S"), content.find("\"Self::zero")),
                ("Self.parse", Some("S"), content.find("Self::parse")),
            ]
        );
    }
}
