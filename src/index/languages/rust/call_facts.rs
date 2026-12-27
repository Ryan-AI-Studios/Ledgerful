//! What a later call needs to know of a Rust `fn` or `mod` (0762): who can see
//! it, how many arguments it takes and where a module is loaded from. A fact is
//! written only when it is certain.

use crate::index::resolve::{META_CALL_MODULE, META_CALL_PARAMS, META_CALL_SCOPE, META_MOD_FILE};
use crate::index::symbols::Symbol;
use crate::index::syntax_tree::Surroundings;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tree_sitter::Node;

/// Attributes that leave the parameters of a function as they are written.
const PLAIN_ATTRIBUTES: [&str; 19] = [
    "allow",
    "warn",
    "deny",
    "forbid",
    "expect",
    "cfg",
    "inline",
    "cold",
    "must_use",
    "doc",
    "deprecated",
    "test",
    "tokio::test",
    "track_caller",
    "no_mangle",
    "ignore",
    "should_panic",
    "instrument",
    "tracing::instrument",
];

/// Write the facts of `node`, a `function_item`, `function_signature_item` or
/// `mod_item`.
pub(super) fn record(
    node: Node<'_>,
    above: &[Node<'_>],
    around: &Surroundings<'_>,
    content: &str,
    metadata: &mut BTreeMap<String, String>,
) {
    match node.kind() {
        "function_item" | "function_signature_item" => {
            if let Some(scope) = call_scope(node, above, content) {
                metadata.insert(META_CALL_SCOPE.to_string(), scope);
            }
            if let Some(params) = call_params(node, around, content) {
                metadata.insert(META_CALL_PARAMS.to_string(), params);
            }
        }
        "mod_item" => {
            if let Some(ways) = module_ways(node, above, around, content) {
                metadata.insert(META_MOD_FILE.to_string(), ways);
            }
        }
        _ => {}
    }
}

/// The index keeps one row per name and kind of a file, such as of two `cfg`
/// twins. A fact stays only when all of them have it; the ways to load a module
/// and the modules of a function add up.
pub(super) fn merge(symbols: &mut [Symbol]) {
    let mut rows: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (i, symbol) in symbols.iter().enumerate() {
        let name = symbol.qualified_name.as_ref().unwrap_or(&symbol.name);
        rows.entry((name.clone(), format!("{:?}", symbol.kind)))
            .or_default()
            .push(i);
    }
    for twins in rows.values().filter(|twins| twins.len() > 1) {
        for key in [META_CALL_SCOPE, META_CALL_PARAMS] {
            let first = symbols[twins[0]].metadata.get(key).cloned();
            if twins
                .iter()
                .any(|i| symbols[*i].metadata.get(key) != first.as_ref())
            {
                for i in twins {
                    symbols[*i].metadata.remove(key);
                }
            }
        }
        let modules: BTreeSet<&str> = twins
            .iter()
            .map(|i| {
                let modules = symbols[*i].metadata.get(META_CALL_MODULE);
                modules.map_or("", String::as_str)
            })
            .collect();
        if modules.len() > 1 {
            let modules = modules.into_iter().collect::<Vec<_>>().join("\n");
            for i in twins {
                symbols[*i]
                    .metadata
                    .insert(META_CALL_MODULE.to_string(), modules.clone());
            }
        }
        let ways: BTreeSet<String> = twins
            .iter()
            .filter_map(|i| symbols[*i].metadata.get(META_MOD_FILE))
            .flat_map(|ways| ways.split('\n'))
            .map(str::to_string)
            .collect();
        if !ways.is_empty() {
            let mut ways = ways.into_iter().collect::<Vec<_>>().join("\n");
            if ways.is_empty() {
                // The plain file twice: says the same to a reader of the ways,
                // and that there is more than one declaration.
                ways.push('\n');
            }
            for i in twins {
                symbols[*i]
                    .metadata
                    .insert(META_MOD_FILE.to_string(), ways.clone());
            }
        }
    }
}

/// The texts of the attributes above `node`.
pub(super) fn attributes<'a>(
    node: Node<'_>,
    around: &Surroundings<'_>,
    content: &'a str,
) -> Vec<&'a str> {
    let mut found = Vec::new();
    let mut previous = around.prev_named_sibling(node);
    while let Some(sibling) = previous {
        match sibling.kind() {
            "attribute_item" => {
                found.extend(sibling.utf8_text(content.as_bytes()).ok());
            }
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        previous = around.prev_named_sibling(sibling);
    }
    found
}

/// `path` of `#[path(..)]` or `#[path = ..]`.
fn attribute_name(attribute: &str) -> &str {
    let inner = attribute.trim_start_matches(['#', '[']);
    let end = inner.find(['(', '=', ']']).unwrap_or(inner.len());
    inner[..end].trim()
}

fn in_inline_module(above: &[Node<'_>]) -> bool {
    above.iter().any(|node| node.kind() == "mod_item")
}

/// Who can see a function; `None` for a public one and for a trait's.
fn call_scope(node: Node<'_>, above: &[Node<'_>], content: &str) -> Option<String> {
    // The node above the list that holds the function.
    let owner = above.iter().rev().nth(1);
    if let Some(owner) = owner
        && (owner.kind() == "trait_item"
            || (owner.kind() == "impl_item" && owner.child_by_field_name("trait").is_some()))
    {
        return None;
    }
    let mut cursor = node.walk();
    let Some(modifier) = node
        .children(&mut cursor)
        .find(|child| child.kind() == "visibility_modifier")
    else {
        return Some("private".to_string());
    };
    let text = modifier.utf8_text(content.as_bytes()).ok()?.trim();
    if text == "crate" {
        return Some("crate".to_string());
    }
    let inner = text
        .strip_prefix("pub")?
        .trim()
        .strip_prefix('(')?
        .strip_suffix(')')?
        .trim();
    let path = match inner.strip_prefix("in") {
        Some(rest) if rest.starts_with(char::is_whitespace) => {
            rest.split_whitespace().collect::<String>()
        }
        _ => inner.to_string(),
    };
    match path.as_str() {
        "crate" => Some("crate".to_string()),
        "self" => Some("private".to_string()),
        // From an inline module, `super` stays inside this file's module.
        "super" if in_inline_module(above) => Some("private".to_string()),
        "super" => Some("super".to_string()),
        path if path.starts_with("crate::") => Some(format!("in {path}")),
        _ => None,
    }
}

/// `2` or `self,2`; `None` when the count is not certain: a variadic function, a
/// `cfg` on a parameter, or an attribute macro that may rewrite them.
fn call_params(node: Node<'_>, around: &Surroundings<'_>, content: &str) -> Option<String> {
    let rewritten = attributes(node, around, content).iter().any(|attribute| {
        let name = attribute_name(attribute);
        !PLAIN_ATTRIBUTES.contains(&name)
            && !name.starts_with("clippy::")
            && !name.starts_with("rustfmt::")
    });
    let list = node.child_by_field_name("parameters")?;
    if rewritten || list.has_error() {
        return None;
    }
    let mut count = 0usize;
    let mut has_self = false;
    let mut cursor = list.walk();
    for child in list.children(&mut cursor) {
        match child.kind() {
            "(" | ")" | "," | "line_comment" | "block_comment" => {}
            "self_parameter" => has_self = true,
            // `self: Arc<Self>` is a parameter with the pattern `self`.
            "parameter" => {
                let pattern = child.child_by_field_name("pattern");
                if pattern.and_then(|p| p.utf8_text(content.as_bytes()).ok()) == Some("self") {
                    has_self = true;
                } else {
                    count += 1;
                }
            }
            _ => return None,
        }
    }
    Some(if has_self {
        format!("self,{count}")
    } else {
        count.to_string()
    })
}

/// The ways `mod name;` can be loaded, one per line. `None` for a module with a
/// body. Inside such a module only the end of the path is known.
fn module_ways(
    node: Node<'_>,
    above: &[Node<'_>],
    around: &Surroundings<'_>,
    content: &str,
) -> Option<String> {
    if node.child_by_field_name("body").is_some() {
        return None;
    }
    let inline = in_inline_module(above);
    let quoted = |text: &str| text.split('"').nth(1).map(str::to_string);
    let file_name = |path: &str| format!("?{}", path.rsplit('/').next().unwrap_or(path));
    let mut maybe = Vec::new();
    for attribute in attributes(node, around, content) {
        match attribute_name(attribute) {
            "path" => {
                let path = quoted(attribute)?;
                return Some(if inline { file_name(&path) } else { path });
            }
            "cfg_attr" => {
                if let Some(path) = attribute
                    .split_once("path")
                    .and_then(|(_, rest)| quoted(rest))
                {
                    maybe.push(file_name(&path));
                }
            }
            _ => {}
        }
    }
    if inline {
        let name = node.child_by_field_name("name")?;
        let name = name.utf8_text(content.as_bytes()).ok()?;
        let name = name.strip_prefix("r#").unwrap_or(name);
        maybe.push(format!("?{name}.rs"));
        maybe.push(format!("?{name}/mod.rs"));
    } else {
        maybe.insert(0, String::new());
    }
    Some(maybe.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::languages::rust::symbols::extract_symbols;

    /// The value of `key` of the one row `name`.
    fn fact(content: &str, name: &str, key: &str) -> Option<String> {
        let symbols = extract_symbols(content).unwrap().unwrap();
        let symbol = symbols
            .iter()
            .rfind(|s| s.qualified_name.as_ref().unwrap_or(&s.name) == name)
            .unwrap();
        symbol.metadata.get(key).cloned()
    }

    #[test]
    fn visibility_is_written_as_the_scope_of_callers() {
        for (content, expected) in [
            ("fn f() {}", Some("private")),
            ("pub(self) fn f() {}", Some("private")),
            ("pub(super) fn f() {}", Some("super")),
            ("pub(crate) fn f() {}", Some("crate")),
            ("pub(in crate) fn f() {}", Some("crate")),
            ("pub(in crate::a::b) fn f() {}", Some("in crate::a::b")),
            ("pub(in super::b) fn f() {}", None),
            ("pub fn f() {}", None),
            ("mod m { pub(super) fn f() {} }", Some("private")),
        ] {
            let found = fact(content, "f", META_CALL_SCOPE);
            assert_eq!(found.as_deref(), expected, "{content}");
        }
        let content = "impl T { fn own(&self) {} }\n\
                       impl Show for T { fn show(&self) {} }\n\
                       trait Named { fn name(&self) {} fn id(&self); }";
        let scope = |name| fact(content, name, META_CALL_SCOPE);
        assert_eq!(scope("T.own").as_deref(), Some("private"));
        for name in ["T.show", "Named.name", "Named.id"] {
            assert_eq!(scope(name), None, "{name}");
        }
    }

    #[test]
    fn parameters_are_counted_beside_self() {
        for (content, expected) in [
            ("fn f() {}", Some("0")),
            ("fn f(a: u8, (b, c): (u8, u8), _: u8,) {}", Some("3")),
            ("fn f(\n    a: u8, // one, two\n    b: u8,\n) {}", Some("2")),
            ("impl T { fn f(&mut self, a: u8) {} }", Some("self,1")),
            ("impl T { fn f(self: Arc<Self>) {} }", Some("self,0")),
            (
                "impl T { fn f(mut self: Box<Self>, a: u8) {} }",
                Some("self,1"),
            ),
            (
                "#[inline]\n#[tracing::instrument(skip(a))]\nfn f(a: u8) {}",
                Some("1"),
            ),
            ("extern \"C\" { fn f(format: *const u8, ...); }", None),
            ("fn f(a: u8, #[cfg(unix)] b: u8) {}", None),
            ("#[inject_context]\nfn f(a: u8) {}", None),
            ("#[cfg_attr(unix, inject)]\nfn f(a: u8) {}", None),
        ] {
            let name = if content.starts_with("impl") {
                "T.f"
            } else {
                "f"
            };
            let found = fact(content, name, META_CALL_PARAMS);
            assert_eq!(found.as_deref(), expected, "{content}");
        }
    }

    #[test]
    fn twins_that_differ_leave_no_fact() {
        let content = "#[cfg(unix)]\nfn f(a: u8) {}\n#[cfg(windows)]\nfn f() {}";
        assert_eq!(fact(content, "f", META_CALL_PARAMS), None);
        assert_eq!(
            fact(content, "f", META_CALL_SCOPE).as_deref(),
            Some("private")
        );
        let content = "impl T { pub fn f(&self) {} }\nimpl T { fn f(&self) {} }";
        assert_eq!(fact(content, "T.f", META_CALL_SCOPE), None);
    }

    #[test]
    fn a_module_says_where_it_is_loaded_from() {
        for (content, expected) in [
            ("mod m;", Some("")),
            ("#[path = \"a/b.rs\"]\nmod m;", Some("a/b.rs")),
            ("mod outer { #[path = \"a/b.rs\"] mod m; }", Some("?b.rs")),
            (
                "#[cfg_attr(unix, path = \"u.rs\")]\nmod m;",
                Some("\n?u.rs"),
            ),
            (
                "#[cfg(unix)]\n#[path = \"u.rs\"]\nmod m;\n#[cfg(windows)]\nmod m;",
                Some("\nu.rs"),
            ),
            ("mod m;\nmod outer { mod m {} }", Some("\n")),
            ("#[cfg(unix)]\nmod m;\n#[cfg(windows)]\nmod m;", Some("\n")),
            ("mod m {}", None),
            ("mod outer { mod m; }", Some("?m.rs\n?m/mod.rs")),
        ] {
            let found = fact(content, "m", META_MOD_FILE);
            assert_eq!(found.as_deref(), expected, "{content:?}");
        }
    }
}
