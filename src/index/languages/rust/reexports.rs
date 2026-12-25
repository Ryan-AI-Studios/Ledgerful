//! The names of a `pub use` declaration (0778). The index has one symbol for the
//! whole declaration. To say what a change does to each name, the comparison of
//! two versions takes the declaration apart.

use crate::index::symbols::{META_NARROWED_VISIBILITY, META_NOT_INDEXED, Symbol, SymbolKind};
use std::collections::BTreeMap;
use std::ops::Range;
use tree_sitter::Node;

/// A `use` with a visibility, such as `pub use a::{b, c as d};`.
pub(crate) struct Reexport {
    /// From its first attribute on.
    pub whole: Range<usize>,
    declaration: Range<usize>,
    /// The visibility is less than `pub`.
    narrowed: bool,
    pub names: Vec<ReexportedName>,
}

pub(crate) struct ReexportedName {
    name: String,
    /// The bytes of its own part of the declaration.
    pub range: Range<usize>,
    lines: (usize, usize),
    /// The declaration as it would be for this name alone, with its attributes.
    pub alone: String,
}

impl Reexport {
    /// `None` without a visibility, without a name and when it is broken. `front` is where the first
    /// attribute of `node` begins.
    pub(crate) fn read(node: Node, front: usize, content: &str) -> Option<Self> {
        if node.has_error() {
            return None;
        }
        let mut cursor = node.walk();
        let visibility = node
            .children(&mut cursor)
            .find(|child| child.kind() == "visibility_modifier")?;
        let mut head = String::new();
        for attribute in attributes(node).into_iter().rev() {
            head.push_str(&code(attribute, content));
            head.push('\n');
        }
        head.push_str(&code(visibility, content));

        let mut names = Vec::new();
        let mut open = vec![(node.child_by_field_name("argument")?, String::new())];
        while let Some((part, prefix)) = open.pop() {
            let path_of = |field: &str| {
                let path = part.child_by_field_name(field);
                join(&prefix, &path.map_or(String::new(), |p| code(p, content)))
            };
            let (path, alias) = match part.kind() {
                "scoped_use_list" | "use_list" => {
                    let mut inner = path_of("path");
                    let mut cursor = part.walk();
                    // `::{a, b}` has no path, but its `::` counts.
                    if part.child_by_field_name("path").is_none()
                        && part.children(&mut cursor).any(|child| child.kind() == "::")
                    {
                        inner.push_str("::");
                    }
                    let list = part.child_by_field_name("list").unwrap_or(part);
                    let mut cursor = list.walk();
                    let mut parts: Vec<Node> = list
                        .named_children(&mut cursor)
                        .filter(|child| !child.kind().ends_with("comment"))
                        .collect();
                    parts.reverse();
                    open.extend(parts.into_iter().map(|child| (child, inner.clone())));
                    continue;
                }
                "use_as_clause" => {
                    let alias = part.child_by_field_name("alias");
                    (path_of("path"), alias.map(|a| code(a, content)))
                }
                _ => (join(&prefix, &code(part, content)), None),
            };
            let Some(name) = alias.clone().or_else(|| name_of(&path)) else {
                continue;
            };
            let alias = alias.map_or(String::new(), |alias| format!(" as {alias}"));
            names.push(ReexportedName {
                name,
                range: part.byte_range(),
                lines: (part.start_position().row + 1, part.end_position().row + 1),
                alone: format!("{head} use {path}{alias};"),
            });
        }
        (!names.is_empty()).then(|| Self {
            whole: front..node.end_byte(),
            declaration: node.byte_range(),
            narrowed: code(visibility, content) != "pub",
            names,
        })
    }
}

/// Put one symbol for each name in the place of the one for the declaration.
/// `pub use super::*` had none and gets one, so that `super::*` is the same name
/// alone and in a list.
pub(crate) fn split(symbols: Vec<Symbol>, reexports: &[Reexport]) -> Vec<Symbol> {
    let mut found = Vec::with_capacity(symbols.len());
    let places: BTreeMap<i32, usize> = reexports
        .iter()
        .enumerate()
        .filter_map(|(index, r)| Some((i32::try_from(r.declaration.start).ok()?, index)))
        .collect();
    let mut without_symbol = vec![true; reexports.len()];
    for symbol in symbols {
        let declaration = if symbol.metadata.contains_key("reexport") {
            symbol
                .byte_start
                .and_then(|start| places.get(&start))
                .copied()
        } else {
            None
        };
        match declaration {
            Some(index) => {
                without_symbol[index] = false;
                reexports[index].add_names(&symbol, &mut found);
            }
            None => found.push(symbol),
        }
    }
    for (declaration, _) in reexports.iter().zip(without_symbol).filter(|(_, w)| *w) {
        let mut metadata = BTreeMap::from([("reexport".to_string(), "true".to_string())]);
        if declaration.narrowed {
            metadata.insert(META_NARROWED_VISIBILITY.to_string(), "true".to_string());
        }
        let symbol = Symbol {
            name: String::new(),
            kind: SymbolKind::Type,
            is_public: true,
            cognitive_complexity: None,
            cyclomatic_complexity: None,
            line_start: None,
            line_end: None,
            qualified_name: None,
            byte_start: None,
            byte_end: None,
            entrypoint_kind: None,
            metadata,
        };
        declaration.add_names(&symbol, &mut found);
    }
    found
}

impl Reexport {
    /// One copy of `symbol`, the one of the declaration, for each name.
    fn add_names(&self, symbol: &Symbol, found: &mut Vec<Symbol>) {
        let number = |n: usize| i32::try_from(n).ok();
        let indexed = self.names.iter().rposition(|part| part.name == symbol.name);
        for (index, part) in self.names.iter().enumerate() {
            let mut own = Symbol {
                name: part.name.clone(),
                byte_start: number(part.range.start),
                byte_end: number(part.range.end),
                line_start: number(part.lines.0),
                line_end: number(part.lines.1),
                ..symbol.clone()
            };
            if indexed != Some(index) {
                own.cognitive_complexity = None;
                own.cyclomatic_complexity = None;
                own.metadata
                    .insert(META_NOT_INDEXED.to_string(), "true".to_string());
            }
            found.push(own);
        }
    }
}

/// The attributes above `node`, the nearest first.
fn attributes(node: Node) -> Vec<Node> {
    let mut found = Vec::new();
    let mut previous = node.prev_named_sibling();
    while let Some(sibling) = previous {
        match sibling.kind() {
            "attribute_item" => found.push(sibling),
            kind if kind.ends_with("comment") => {}
            _ => break,
        }
        previous = sibling.prev_named_sibling();
    }
    found
}

/// The text of `node` without comments, and with a blank only between two words.
/// A string stays as it is written.
fn code(node: Node, content: &str) -> String {
    let mut text = String::new();
    let mut open = vec![node];
    while let Some(part) = open.pop() {
        if part.kind().ends_with("comment") {
            continue;
        }
        if part.child_count() == 0 || part.kind().ends_with("string_literal") {
            let token = part.utf8_text(content.as_bytes()).unwrap_or("");
            let word = |c: char| c.is_alphanumeric() || c == '_';
            if text.ends_with(word) && token.starts_with(word) {
                text.push(' ');
            }
            text.push_str(&token.replace('\r', ""));
            continue;
        }
        let mut cursor = part.walk();
        let mut parts: Vec<Node> = part.children(&mut cursor).collect();
        parts.reverse();
        open.extend(parts);
    }
    text
}

fn join(prefix: &str, path: &str) -> String {
    match (prefix, path) {
        ("", _) => path.to_string(),
        (_, "") => prefix.to_string(),
        _ if prefix.ends_with("::") => format!("{prefix}{path}"),
        _ => format!("{prefix}::{path}"),
    }
}

/// The name that `path` brings in: its last part, for `a::{self}` the one before
/// it. `a::*` has no name of its own.
fn name_of(path: &str) -> Option<String> {
    let mut parts = path.rsplit("::").filter(|part| !part.is_empty());
    let last = parts.next()?;
    Some(match (last, parts.next()) {
        ("self", Some(module)) => module.to_string(),
        ("*", Some(module)) => format!("{module}::*"),
        ("*", None) => path.to_string(),
        _ => last.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use crate::index::languages::{parse_symbols, split_reexports, syntax_facts};
    use std::path::Path;

    fn names(content: &str) -> Vec<(String, String)> {
        let facts = syntax_facts(Path::new("lib.rs"), content).unwrap();
        let names = facts.reexports.into_iter().flat_map(|r| r.names);
        names.map(|n| (n.name, n.alone)).collect()
    }

    #[test]
    fn each_name_has_a_declaration_of_its_own() {
        for (content, expected) in [
            ("pub use a;", vec![("a", "pub use a;")]),
            ("pub use a::b;", vec![("b", "pub use a::b;")]),
            ("pub use ::a::b;", vec![("b", "pub use ::a::b;")]),
            ("pub use self::b;", vec![("b", "pub use self::b;")]),
            ("pub use a::r#type;", vec![("r#type", "pub use a::r#type;")]),
            ("pub use a::b as c;", vec![("c", "pub use a::b as c;")]),
            ("pub use a::T as _;", vec![("_", "pub use a::T as _;")]),
            ("pub use a::b::*;", vec![("b::*", "pub use a::b::*;")]),
            (
                "pub use {a, b::c};",
                vec![("a", "pub use a;"), ("c", "pub use b::c;")],
            ),
            (
                "pub(crate) use a::{self, self as s, b, *};",
                vec![
                    ("a", "pub(crate) use a::self;"),
                    ("s", "pub(crate) use a::self as s;"),
                    ("b", "pub(crate) use a::b;"),
                    ("a::*", "pub(crate) use a::*;"),
                ],
            ),
            (
                "#[cfg(unix)]\n// why\n#[doc(hidden)]\npub use a::{\n    // first\n    b::{c, d as e}, /* x */ f :: g,\n};",
                vec![
                    ("c", "#[cfg(unix)]\n#[doc(hidden)]\npub use a::b::c;"),
                    ("e", "#[cfg(unix)]\n#[doc(hidden)]\npub use a::b::d as e;"),
                    ("g", "#[cfg(unix)]\n#[doc(hidden)]\npub use a::f::g;"),
                ],
            ),
            (
                "pub use ::{a::b, c, d::{e, *}};",
                vec![
                    ("b", "pub use ::a::b;"),
                    ("c", "pub use ::c;"),
                    ("e", "pub use ::d::e;"),
                    ("d::*", "pub use ::d::*;"),
                ],
            ),
            ("pub use ::*;", vec![("::*", "pub use ::*;")]),
            (
                "#[cfg(/* x */ all(unix, feature = \"a b\"))]\npub(/* y */ in crate::a) use c::d;",
                vec![(
                    "d",
                    "#[cfg(all(unix,feature=\"a b\"))]\npub(in crate::a) use c::d;",
                )],
            ),
            (
                "#[doc = \"x\\n y  // z\"]\npub use a::b;",
                vec![("b", "#[doc=\"x\\n y  // z\"]\npub use a::b;")],
            ),
            ("pub use a::{b, c d};", vec![]),
            ("pub use super::*;", vec![("super::*", "pub use super::*;")]),
            ("use a::b;", vec![]),
            ("pub use a::{};", vec![]),
        ] {
            let expected: Vec<(String, String)> = expected
                .into_iter()
                .map(|(name, alone)| (name.to_string(), alone.to_string()))
                .collect();
            assert_eq!(names(content), expected, "{content}");
        }
    }

    #[test]
    fn the_symbol_of_a_list_becomes_one_for_each_name() {
        let path = Path::new("lib.rs");
        let content = "pub fn f() {}\n#[cfg(unix)]\npub(super) use a::{\n    b,\n    c as d,\n};\nuse x::y;\npub use e::{};\n";
        let whole = parse_symbols(path, content).unwrap().unwrap();
        let split = split_reexports(path, content, whole.clone());
        let found: Vec<_> = split
            .iter()
            .map(|s| (s.name.as_str(), s.line_start, s.is_public, s.is_exported()))
            .collect();
        assert_eq!(
            found,
            [
                ("f", Some(1), true, true),
                ("b", Some(4), true, false),
                ("d", Some(5), true, false),
                // Without a name it stays as it is.
                ("e", Some(8), true, true),
            ]
        );
        assert_eq!(split[1].metadata.get("cfg").unwrap(), "#[cfg(unix)]");
        assert_eq!(split[0], whole[0]);
        // The index has the last name of a list only.
        let indexed: Vec<_> = split.iter().map(|s| s.is_indexed()).collect();
        assert_eq!(indexed, [true, false, true, true]);
        let content = "pub(crate) use super::*;\n";
        let whole = parse_symbols(path, content).unwrap().unwrap();
        let split = split_reexports(path, content, whole);
        assert_eq!(split.len(), 1);
        assert_eq!(
            (split[0].name.as_str(), split[0].line_start),
            ("super::*", Some(1))
        );
        assert!(split[0].is_public && !split[0].is_exported() && !split[0].is_indexed());
        // Another language and a file without `pub use` stay as they are.
        let other = parse_symbols(Path::new("a.py"), "def f(): pass\n")
            .unwrap()
            .unwrap();
        assert_eq!(
            split_reexports(Path::new("a.py"), "def f(): pass\n", other.clone()),
            other
        );
    }
}
