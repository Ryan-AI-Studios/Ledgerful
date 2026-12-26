//! Calls inside macros such as `assert_eq!(load(), 1)` (0793).
//!
//! The grammar gives the arguments of a macro as loose tokens. Those of the macros
//! below are expressions, so a copy of the file in which they look like plain calls,
//! `assert_eq (load(), 1)`, is parsed. Each byte keeps its place in the copy.

use tree_sitter::{Node, Parser, Tree};

/// Macros whose arguments are expressions, some with `name = ` before them.
const EXPRESSION_MACROS: &[&str] = &[
    "anyhow",
    "assert",
    "assert_eq",
    "assert_ne",
    "bail",
    "dbg",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "ensure",
    "eprint",
    "eprintln",
    "format",
    "format_args",
    "join",
    "miette",
    "panic",
    "print",
    "println",
    "prop_assert",
    "prop_assert_eq",
    "prop_assert_ne",
    "todo",
    "try_join",
    "unimplemented",
    "unreachable",
    "vec",
    "write",
    "writeln",
];
/// Of these only the first argument is an expression; a pattern follows.
const PATTERN_MACROS: &[&str] = &["assert_matches", "debug_assert_matches", "matches"];

/// How often a file is parsed again without the macros that do not read as calls.
const MAX_ROUNDS: usize = 5;

/// A macro that is read as a call: the bytes from its `!` to its last bracket.
struct ReadMacro {
    bang: usize,
    open: usize,
    close: usize,
    /// Commas, semicolons and patterns to write in another way.
    edits: Vec<(usize, usize, u8)>,
}

/// The tree of `content` with these macros as calls. `None` when there are none.
/// A macro that does not read as a call is left as it is.
pub(super) fn parse_with_macros(parser: &mut Parser, content: &str, tree: &Tree) -> Option<Tree> {
    if tree.root_node().has_error() {
        return None;
    }
    let mut macros = Vec::new();
    collect(tree.root_node(), content, &mut macros);
    for _ in 0..MAX_ROUNDS {
        if macros.is_empty() {
            return None;
        }
        let read = crate::index::syntax_tree::parse(parser, with_calls(content, &macros)).ok()?;
        if !read.root_node().has_error() {
            return Some(read);
        }
        let mut errors = Vec::new();
        collect_errors(read.root_node(), &mut errors);
        let before = macros.len();
        macros.retain(|m| {
            errors
                .iter()
                .all(|(start, end)| *end < m.bang || m.close < *start)
        });
        if macros.len() == before {
            // The parser found the error beside the macro that made it.
            let at = errors.first().map_or(0, |(start, _)| *start);
            let nearest = macros.partition_point(|m| m.bang <= at).saturating_sub(1);
            macros.remove(nearest);
        }
    }
    None
}

/// Whether the callee that ends at `end` is the name of a macro in `content`.
pub(super) fn is_macro_name(content: &str, end: usize) -> bool {
    content.as_bytes().get(end) == Some(&b'!')
}

fn collect(node: Node<'_>, content: &str, macros: &mut Vec<ReadMacro>) {
    match node.kind() {
        "attribute_item" | "inner_attribute_item" | "macro_definition" => return,
        "token_tree" => match macro_name(node, content) {
            Some(name) if EXPRESSION_MACROS.contains(&name) => {
                macros.extend(ReadMacro::of(node, content, false));
            }
            Some(name) if PATTERN_MACROS.contains(&name) => {
                macros.extend(ReadMacro::of(node, content, true));
            }
            // The tokens of any other macro can mean anything.
            Some(_) => return,
            None => {}
        },
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect(child, content, macros);
    }
}

/// The name before the `!` right before a list of tokens.
fn macro_name<'a>(tokens: Node<'_>, content: &'a str) -> Option<&'a str> {
    let before = content[..tokens.start_byte()]
        .trim_end()
        .strip_suffix('!')?;
    let start = before
        .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
        .map_or(0, |at| {
            at + before[at..].chars().next().map_or(1, char::len_utf8)
        });
    (start < before.len()).then(|| &before[start..])
}

impl ReadMacro {
    fn of(tokens: Node<'_>, content: &str, has_pattern: bool) -> Option<Self> {
        let bytes = content.as_bytes();
        let (open, close) = (tokens.start_byte(), tokens.end_byte().checked_sub(1)?);
        let bang = open.checked_sub(1)?;
        if bytes[bang] != b'!' || !matches!(bytes[open], b'(' | b'[') {
            return None;
        }
        let mut edits = Vec::new();
        // Inside `load::<A, B>()` or `<T as Tr<A, B>>::load()`.
        let mut generics = 0_usize;
        let mut before = "";
        let mut cursor = tokens.walk();
        for token in tokens.children(&mut cursor) {
            let text = &content[token.byte_range()];
            match text {
                "<" if generics > 0 || !is_value_end(before) => generics += 1,
                ">" => generics = generics.saturating_sub(1),
                ">>" => generics = generics.saturating_sub(2),
                _ => {}
            }
            before = text;
            // `vec![0; n]`
            if text == ";" {
                edits.push((token.start_byte(), token.end_byte(), b','));
            } else if has_pattern && generics == 0 && text == "," {
                edits.push((token.start_byte(), close, b' '));
                break;
            }
        }
        Some(Self {
            bang,
            open,
            close,
            edits,
        })
    }
}

/// Whether a value can end with `token`, so that `<` after it compares.
fn is_value_end(token: &str) -> bool {
    token.ends_with(|c: char| c.is_alphanumeric() || "_)]}\"'?".contains(c))
}

fn with_calls(content: &str, macros: &[ReadMacro]) -> Vec<u8> {
    let mut bytes = content.as_bytes().to_vec();
    for read in macros {
        bytes[read.bang] = b' ';
        bytes[read.open] = b'(';
        bytes[read.close] = b')';
    }
    // A pattern can hold a macro, so the blanks come last.
    for blank in [false, true] {
        for (start, end, byte) in macros.iter().flat_map(|read| &read.edits) {
            if (*byte == b' ') == blank {
                bytes[*start..*end].fill(*byte);
            }
        }
    }
    bytes
}

fn collect_errors(node: Node<'_>, errors: &mut Vec<(usize, usize)>) {
    if node.is_error() || node.is_missing() {
        errors.push((node.start_byte(), node.end_byte()));
        return;
    }
    if node.has_error() {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            collect_errors(child, errors);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::index::languages::rust::extract_calls;
    use std::path::Path;

    /// `caller>callee` of every call, in the order of the text.
    fn calls(content: &str) -> Vec<String> {
        let mut calls = extract_calls(Path::new("a.rs"), content, &[]).unwrap();
        calls.retain(|call| !call.evidence.starts_with("value:"));
        calls.sort_by_key(|call| call.at);
        calls
            .iter()
            .map(|call| format!("{}>{}", call.caller_name, call.callee_name))
            .collect()
    }

    #[test]
    fn a_call_in_the_arguments_of_a_macro_is_a_call() {
        for (body, expected) in [
            ("assert_eq!(load(), 1);", &["f>load"][..]),
            ("assert!(a.is_on(), \"{}\", why());", &["f>is_on", "f>why"]),
            (
                "std::assert_eq!(super::load(), T::new());",
                &["f>super.load", "f>T.new"],
            ),
            ("let a = vec![one(), two()];", &["f>one", "f>two"]),
            ("let a = vec![one(); count()];", &["f>one", "f>count"]),
            ("let a = vec![one()].len();", &["f>len", "f>one"]),
            (
                "println!(\"{a} {b}\", a = one(), b = two(),);",
                &["f>one", "f>two"],
            ),
            ("write!(out, \"{}\", one())?;", &["f>one"]),
            (
                "assert_eq!(format!(\"{}\", one()), vec![two()]);",
                &["f>one", "f>two"],
            ),
            (
                "assert!(matches!(load(), Some(x) if x > size()));",
                &["f>load"],
            ),
            (
                "assert!(matches!(load(), T { a: [_, ..], .. }), \"é\");",
                &["f>load"],
            ),
            (
                "assert!(matches!(load::<A, Vec<Vec<B>>>(), Some(_)) && other());",
                &["f>load", "f>other"],
            ),
            (
                "assert!(matches!(<T as Tr<A, B>>::load(), Some(_)) && other());",
                &["f><T as Tr<A, B>>.load", "f>other"],
            ),
            (
                "assert_eq!(matches!(a.collect::<Map<_, _>>().len(), 0), true); assert_eq!(load(), 1);",
                &["f>collect", "f>len", "f>load"],
            ),
            (
                "assert!(matches!(size() < 2, true) && other());",
                &["f>size", "f>other"],
            ),
            // The error stands beside the macro here.
            (
                "assert_eq!(matches!(a as Map<A, B>, _), true); assert_eq!(load(), 1);",
                &["f>load"],
            ),
            (
                "assert!(matches!(load(), Some(x) if x == vec![0; 2]) && other());",
                &["f>load", "f>other"],
            ),
            (
                "assert_matches!(load(), Some(_), \"{}\", why());",
                &["f>load"],
            ),
            (
                "assert!(all().iter().all(|x| check(x)));",
                &["f>all", "f>iter", "f>all", "f>check"],
            ),
            ("panic!(\"é {}\", why()); next();", &["f>why", "f>next"]),
            (
                "assert_eq!(\n    load(),\n    1,\n);\nnext()",
                &["f>load", "f>next"],
            ),
            // Not an expression, or not known to be one.
            ("json!({ \"a\": load() }); next();", &["f>next"]),
            ("select! { x = load() => {} } next();", &["f>next"]),
            ("vec!{ load() }; next();", &["f>next"]),
            // One that does not read as a call takes no other with it.
            (
                "panic!(why() => 1); assert!(load()); next();",
                &["f>load", "f>next"],
            ),
            (
                "println!(\"load()\"); /* assert!(load()) */ next();",
                &["f>next"],
            ),
        ] {
            let content = format!("fn f() {{ {body} }}\nfn g() {{ h(); }}\n");
            let mut found = calls(&content);
            assert_eq!(found.pop().as_deref(), Some("g>h"), "{body}");
            found.sort();
            let mut expected = expected.to_vec();
            expected.sort_unstable();
            assert_eq!(found, expected, "{body}");
        }
    }

    #[test]
    fn a_value_in_a_macro_is_still_a_value() {
        use crate::index::call_graph::CallKind;
        let content = "fn f(load: F) { assert_eq!(load(), other()); }";
        let calls = extract_calls(Path::new("a.rs"), content, &[]).unwrap();
        let kinds: Vec<_> = calls
            .iter()
            .map(|c| (c.callee_name.as_str(), c.call_kind.clone()))
            .collect();
        assert_eq!(
            kinds,
            [("load", CallKind::Dynamic), ("other", CallKind::Direct)]
        );
        assert_eq!(calls[0].at, content.find("load()"));
    }

    #[test]
    fn a_macro_in_a_macro_of_the_file_stays_unread() {
        let content =
            "macro_rules! m { ($a:expr) => { assert!(load($a)) }; }\nfn f() { m!(one()); two(); }";
        assert_eq!(calls(content), ["f>two"]);
    }
}
