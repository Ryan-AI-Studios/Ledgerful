use crate::index::languages::typescript::select_ts_language;
use crate::index::syntax_tree;
use regex::Regex;
use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;
use tree_sitter::{Language, Node, Parser};

/// The entries of `found` whose place in `text` is code (0837). A place in a
/// comment, or in the text of a string, template, regular expression or JSX, is
/// dropped. Code inside such a text, as in `${..}`, counts.
///
/// Every place stays when `text` has no tree. A text with nothing found is not
/// parsed.
pub(crate) fn in_code<T>(
    path: &Path,
    text: &str,
    mut found: Vec<(T, Range<usize>)>,
) -> Vec<(T, Range<usize>)> {
    if found.is_empty() {
        return found;
    }
    let Some(language) = language(path) else {
        return found;
    };
    let mut parser = Parser::new();
    if parser.set_language(&language).is_err() {
        return found;
    }
    let Ok(tree) = syntax_tree::parse(&mut parser, text) else {
        return found;
    };
    found.retain(|(_, at)| !in_text(tree.root_node(), at.start));
    found
}

fn language(path: &Path) -> Option<Language> {
    match path.extension()?.to_str()? {
        "rs" => Some(tree_sitter_rust::LANGUAGE.into()),
        "py" => Some(tree_sitter_python::LANGUAGE.into()),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => {
            Some(select_ts_language(Some(path)))
        }
        _ => None,
    }
}

/// Whether byte `at` is in a comment or in the text of a string. The nodes from
/// the root down to it decide, the innermost last.
fn in_text(root: Node<'_>, at: usize) -> bool {
    let mut cursor = root.walk();
    let mut inside = false;
    loop {
        let node = cursor.node();
        match node.kind() {
            "comment" | "line_comment" | "block_comment" | "html_comment" | "hash_bang_line"
            | "jsx_text" => return true,
            // A place at the first byte is a quoted name of a list, as in
            // `const { 'A': a } = process.env`.
            "string"
            | "string_literal"
            | "raw_string_literal"
            | "template_string"
            | "template_literal_type"
            | "regex" => inside |= node.start_byte() < at,
            "interpolation" | "template_substitution" | "template_type" => inside = false,
            _ => {}
        }
        if cursor.goto_first_child_for_byte(at).is_none() || cursor.node().start_byte() > at {
            return inside;
        }
    }
}

// --- Rust Patterns ---
pub static RUST_ENV_VAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?:std::)?env::var\("([^"]+)"\)"#).unwrap());
pub static RUST_ENV_VAR_OS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?:std::)?env::var_os\("([^"]+)"\)"#).unwrap());
pub static RUST_ENV_MACRO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"env!\("([^"]+)"\)"#).unwrap());
pub static RUST_OPTION_ENV: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"option_env!\("([^"]+)"\)"#).unwrap());
pub static RUST_ENV_VAR_DEFAULT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:std::)?env::var\("([^"]+)"\)\.(?:unwrap_or|unwrap_or_else)"#).unwrap()
});
pub static RUST_SET_ENV: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?:std::)?env::set_var\("([^"]+)""#).unwrap());

// --- TS/JS ---
/// How a script uses an environment variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptEnvUse {
    Read,
    ReadWithDefault,
    Write,
}

/// `process.env.NAME`, `process.env["NAME"]` and the same of `import.meta`.
static SCRIPT_ENV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"\b(?:process|import\.meta)(?:\?\.|\.)env(?:\??\.([\w$]+)|(?:\?\.)?\[\s*['"]([^'"]+)['"]\s*\])"#,
    )
    .unwrap()
});
/// `= process.env`, after which the environment may be taken apart.
static SCRIPT_ENV_ASSIGNED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"=\s*(?:process|import\.meta)(?:\?\.|\.)env\b").unwrap());
/// The start of `const {`, `({` or `, {`: names to take out of a value.
static SCRIPT_LIST_START: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:\b(?:const|let|var)|[(,])\s*\{").unwrap());
/// What follows the last dot of a file such as `lib/process.env.js`.
const FILE_ENDINGS: [&str; 9] = ["js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "json"];
/// How far before `= process.env` its list of names may start.
const MAX_LIST_BYTES: usize = 8_000;

/// The environment variables that a script names, with the bytes of each place.
/// Every place is a read; one with a default or a write counts as that too.
pub fn script_env_vars(content: &str) -> Vec<(&str, ScriptEnvUse, Range<usize>)> {
    let mut found = Vec::new();
    for capture in SCRIPT_ENV.captures_iter(content) {
        let (Some(whole), Some(name)) = (capture.get(0), capture.get(1).or(capture.get(2))) else {
            continue;
        };
        let rest = &content[whole.end()..];
        // `process.env.hasOwnProperty(..)` is no variable, nor is the file
        // `./process.env.js`. `a/process.env.B` is a division.
        let before = &content[..whole.start()];
        let path = ["./", "//"].iter().any(|end| before.ends_with(end))
            || (before.ends_with('/') && FILE_ENDINGS.contains(&name.as_str()));
        if capture.get(1).is_some() && (path || rest.starts_with('(')) {
            continue;
        }
        found.push((name.as_str(), ScriptEnvUse::Read, whole.range()));
        // The `!` of TypeScript, as in `process.env.A! || b`, but not `!=`.
        let next = match rest.strip_prefix('!') {
            Some(after) if !after.starts_with('=') => after.trim_start(),
            _ => rest.trim_start(),
        };
        let operator = whole.end() + (rest.len() - next.len());
        if next.starts_with("||") || next.starts_with("??") {
            let at = whole.start()..operator + 2;
            found.push((name.as_str(), ScriptEnvUse::ReadWithDefault, at));
        }
        let assigned = ["||", "??", "&&", "+"]
            .iter()
            .find_map(|prefix| next.strip_prefix(prefix))
            .unwrap_or(next);
        if assigned.starts_with('=') && !assigned.starts_with("==") && !assigned.starts_with("=>") {
            let at = whole.start()..operator + (next.len() - assigned.len()) + 1;
            found.push((name.as_str(), ScriptEnvUse::Write, at));
        }
    }
    for assigned in SCRIPT_ENV_ASSIGNED.find_iter(content) {
        // `= process.env.NAME` takes a variable apart, not the environment.
        let rest = content[assigned.end()..].trim_start();
        if ["?.", ".", "["].iter().any(|next| rest.starts_with(next)) {
            continue;
        }
        let from = content.floor_char_boundary(assigned.start().saturating_sub(MAX_LIST_BYTES));
        let before = &content[from..assigned.start()];
        let starts: Vec<usize> = SCRIPT_LIST_START
            .find_iter(before)
            .map(|start| start.end() - 1)
            .collect();
        // The nearest one that ends here: a default can hold others.
        let names = starts
            .iter()
            .rev()
            .take(50)
            .find_map(|start| Some((*start, destructured_names(&before[*start..])?)));
        let Some((start, names)) = names else {
            continue;
        };
        for (name, has_default, at) in names {
            let at = from + start + at.start..from + start + at.end;
            found.push((name, ScriptEnvUse::Read, at.clone()));
            if has_default {
                found.push((name, ScriptEnvUse::ReadWithDefault, at));
            }
        }
    }
    found
}

/// The keys of `{ A, B: alias, C = "x" }`, whether each has a default, and its
/// bytes. `None` when `text` is not such a list, perhaps with a type behind it.
fn destructured_names(text: &str) -> Option<Vec<(&str, bool, Range<usize>)>> {
    let marks = code_marks(text)?;
    let close = marks
        .iter()
        .position(|mark| mark.byte == b'}' && mark.depth == 0)?;
    // `=>` of a function type is no assignment.
    let assigns =
        |mark: &Mark| mark.byte == b'=' && text.as_bytes().get(mark.at + 1) != Some(&b'>');
    if let Some((first, kind)) = marks[close + 1..].split_first() {
        if first.byte != b':' {
            return None;
        }
        // The `<` that are open: a comma in `Record<string, string>` is of the
        // type, any other starts the next parameter.
        let mut generics = 0_usize;
        for mark in kind.iter().filter(|mark| mark.depth == 0) {
            match mark.byte {
                b'<' => generics += 1,
                b'>' if !text[..mark.at].ends_with('=') => {
                    generics = generics.saturating_sub(1);
                }
                b',' if generics == 0 => return None,
                b';' => return None,
                _ if assigns(mark) => return None,
                _ => {}
            }
        }
    }
    let names = marks[1..close]
        .split(|mark| mark.byte == b',' && mark.depth == 1)
        .filter_map(|item| {
            let (first, last) = (item.first()?, item.last()?);
            let key = &text[first.at..];
            let name = match first.byte {
                quote @ (b'"' | b'\'') => key[1..].split(char::from(quote)).next()?,
                // `...rest` and `[computed]` name none.
                _ => {
                    let end = key.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'));
                    &key[..end?]
                }
            };
            let has_default = item.iter().any(|mark| mark.depth == 1 && assigns(mark));
            let end = text
                .ceil_char_boundary(last.at + 1)
                .max(first.at + name.len());
            (!name.is_empty()).then_some((name, has_default, first.at..end))
        });
    Some(names.collect())
}

/// Where the regular expression that starts at `start` ends, on the same line.
fn regex_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut in_class = false;
    let mut at = start + 1;
    loop {
        match *bytes.get(at)? {
            b'\n' => return None,
            b'\\' => at += 1,
            b'[' => in_class = true,
            b']' => in_class = false,
            b'/' if !in_class => return Some(at + 1),
            _ => {}
        }
        at += 1;
    }
}

/// A byte of code: not in a comment, a string or a template. Of a string or a
/// regular expression only its first byte is one.
struct Mark {
    at: usize,
    byte: u8,
    /// The brackets around it.
    depth: usize,
}

/// `None` when a bracket or a string of `text` is not closed, or closed too often.
fn code_marks(text: &str) -> Option<Vec<Mark>> {
    let bytes = text.as_bytes();
    let mut marks = Vec::new();
    // The open brackets, and `` ` `` for a template.
    let mut open: Vec<u8> = Vec::new();
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let next = bytes.get(at + 1);
        if open.last() == Some(&b'`') {
            match byte {
                b'\\' => at += 1,
                b'`' => {
                    open.pop();
                }
                b'$' if next == Some(&b'{') => {
                    open.push(b'{');
                    at += 1;
                }
                _ => {}
            }
            at += 1;
            continue;
        }
        if byte == b'/' && next == Some(&b'/') {
            at += text[at..].find('\n').unwrap_or(text.len() - at);
            continue;
        }
        if byte == b'/' && next == Some(&b'*') {
            at += 2 + text[at + 2..].find("*/")? + 2;
            continue;
        }
        let operand_next = marks.last().is_some_and(|mark: &Mark| {
            matches!(
                mark.byte,
                b'(' | b'[' | b'{' | b',' | b';' | b'=' | b':' | b'?' | b'!' | b'&' | b'|'
            )
        });
        if byte == b'/'
            && operand_next
            && let Some(end) = regex_end(bytes, at)
        {
            let depth = open.len();
            marks.push(Mark { at, byte, depth });
            at = end;
            continue;
        }
        if matches!(byte, b')' | b']' | b'}') {
            open.pop()?;
        }
        if !byte.is_ascii_whitespace() {
            let depth = open.len();
            marks.push(Mark { at, byte, depth });
        }
        match byte {
            b'(' | b'[' | b'{' | b'`' => open.push(byte),
            b'"' | b'\'' => {
                at += 1;
                while *bytes.get(at)? != byte {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
            }
            _ => {}
        }
        at += 1;
    }
    open.is_empty().then_some(marks)
}

// --- Python Patterns ---
pub static PY_ENV_GET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"os\.(?:environ\.get|getenv)\(['"]([^'"]+)['"]\)"#).unwrap());
pub static PY_ENVIRON_GET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\benviron\.get\(['"]([^'"]+)['"]\)"#).unwrap());
pub static PY_ENV_GET_DEFAULT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"os\.(?:environ\.get|getenv)\(['"]([^'"]+)['"]\s*,\s*"#).unwrap()
});
pub static PY_ENV_INDEXED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"os\.environ\[['"]([^'"]+)['"]\]"#).unwrap());

// --- Runtime Hints (consolidated) ---
pub static CONFIG_HINTS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"\bdotenv\b").unwrap(),
        Regex::new(r"\bconfig\.from_env\b").unwrap(),
        Regex::new(r"\bos\.getenv\b").unwrap(),
    ]
});

#[cfg(test)]
mod tests {
    use super::*;

    /// The names of `text`, each with `r`, `d` (default) and `w` (write).
    fn uses(text: &str) -> Vec<String> {
        let mut names: Vec<(&str, String)> = Vec::new();
        for (name, kind, at) in script_env_vars(text) {
            assert!(text[at].contains(name), "{text}");
            let letter = match kind {
                ScriptEnvUse::Read => 'r',
                ScriptEnvUse::ReadWithDefault => 'd',
                ScriptEnvUse::Write => 'w',
            };
            match names.iter_mut().find(|(known, _)| *known == name) {
                Some((_, letters)) => letters.push(letter),
                None => names.push((name, letter.to_string())),
            }
        }
        names.iter().map(|(n, l)| format!("{n}:{l}")).collect()
    }

    #[test]
    fn a_script_names_its_environment_variables_in_full() {
        for (text, expected) in [
            ("a(process.env.API_URL)", &["API_URL:r"][..]),
            ("process.env.SystemRoot", &["SystemRoot:r"]),
            ("process.env.npm_config_cache;", &["npm_config_cache:r"]),
            ("process.env[\"A-b\"]", &["A-b:r"]),
            ("process.env?.A", &["A:r"]),
            ("process.env?.['A']", &["A:r"]),
            ("import.meta.env.VITE_a", &["VITE_a:r"]),
            // A comparison and an arrow are no writes.
            ("process.env.A === \"1\"", &["A:r"]),
            ("process.env.A == b", &["A:r"]),
            ("process.env.A !== b", &["A:r"]),
            ("process.env.A => b", &["A:r"]),
            ("process.env.A = b", &["A:rw"]),
            ("process.env['A'] = b", &["A:rw"]),
            ("process.env.A = \"\u{e9}\"", &["A:rw"]),
            ("process.env.A || b", &["A:rd"]),
            ("process.env.A\n  ?? b", &["A:rd"]),
            ("process.env['A'] ?? b", &["A:rd"]),
            ("process.env.A! || b", &["A:rd"]),
            ("process.env.A!== b", &["A:r"]),
            ("process.env.A ??= b", &["A:rdw"]),
            ("process.env.A &&= b", &["A:rw"]),
            ("process.env.A && b", &["A:r"]),
            // No name in the text.
            ("process.env[name] = b", &[]),
            ("process.env", &[]),
            ("process.env.hasOwnProperty('A')", &[]),
            ("process.environment.A", &[]),
            ("myprocess.env.A", &[]),
            ("import c from './process.env.js'", &[]),
            ("import c from 'lib/process.env.js'", &[]),
            ("process?.env.A", &["A:r"]),
            ("a=t/process.env.SCALE", &["SCALE:r"]),
            ("process.env.GR\u{d6}SSE", &["GR\u{d6}SSE:r"]),
        ] {
            assert_eq!(uses(text), expected, "{text}");
        }
    }

    #[test]
    fn all_variables_of_a_destructuring_are_read() {
        for (text, expected) in [
            ("const { A } = process.env;", &["A:r"][..]),
            ("const {A,b} = process.env", &["A:r", "b:r"]),
            ("let {\n  A,\n  B,\n} = process.env\n", &["A:r", "B:r"]),
            (
                "const { A: one, 'B-c': two } = process.env",
                &["A:r", "B-c:r"],
            ),
            (
                "const { A = \"x, y\", B = f(1, 2), C: c = [3, 4], D } = process.env",
                &["A:rd", "B:rd", "C:rd", "D:r"],
            ),
            ("const { A, ...rest } = process.env", &["A:r"]),
            (
                "const { // one, two\n A, /* B, */ C } = process.env",
                &["A:r", "C:r"],
            ),
            ("const { A }: Env = process.env", &["A:r"]),
            ("const { A } = import.meta.env", &["A:r"]),
            ("({ A } = process.env)", &["A:r"]),
            ("const {} = process.env", &[]),
            // Braces, brackets and quotes in a default or a comment.
            (
                "const { URL = `http://${HOST}`, TOKEN } = process.env;",
                &["URL:rd", "TOKEN:r"],
            ),
            (
                "const { A = `a${f({ b: `}` })}`, B } = process.env",
                &["A:rd", "B:r"],
            ),
            ("const { A = \"{}\", B } = process.env", &["A:rd", "B:r"]),
            ("const { A = {}, B } = process.env", &["A:rd", "B:r"]),
            (
                "const { A = f({ x: 1 }, { y }), B } = process.env",
                &["A:rd", "B:r"],
            ),
            ("const { A = () => 1, B } = process.env", &["A:rd", "B:r"]),
            (
                "const { A, // see {x}, it's\n B } = process.env",
                &["A:r", "B:r"],
            ),
            (
                "const { A = 'it\\'s }', B } = process.env",
                &["A:rd", "B:r"],
            ),
            ("const { A: { length }, B } = process.env", &["A:r", "B:r"]),
            ("const { [key]: a, B } = process.env", &["B:r"]),
            // The names stand in the list, not in its type.
            (
                "const { A }: { B?: string; A?: string } = process.env;",
                &["A:r"],
            ),
            (
                "const { A = 'x', C }: {\n  A?: string\n  C: () => void\n} = process.env;",
                &["A:rd", "C:r"],
            ),
            ("const env: { A: string; B: string } = process.env", &[]),
            ("const env: Pick<Env, { A: string }> = process.env", &[]),
            ("f({ A: b }); c = process.env", &[]),
            ("const { A } = b, c = process.env", &[]),
            (
                "function f({ A, B }: Env = process.env) {}",
                &["A:r", "B:r"],
            ),
            // Another parameter before the environment names nothing.
            (
                "function f({ a, b }: Options, env: NodeJS.ProcessEnv = process.env) {}",
                &[],
            ),
            ("function f(a: A, { b }: Flags, env = process.env) {}", &[]),
            ("function f({ a }: M<A, B>, env = process.env) {}", &[]),
            ("function f({ a }, env = process.env) {}", &[]),
            (
                "const { A }: Record<string, () => Map<B, C>> = process.env",
                &["A:r"],
            ),
            // A quote or a bracket in a regular expression opens nothing.
            (
                "const { Q = s.replace(/'/g, \"\"), B } = process.env",
                &["Q:rd", "B:r"],
            ),
            (
                "const { R = /[{/]\\/}/, B } = process.env",
                &["R:rd", "B:r"],
            ),
            ("const { N = a / 2 / b, B } = process.env", &["N:rd", "B:r"]),
            ("const x = 1, { A } = process.env", &["A:r"]),
            ("const { A, B } = process?.env", &["A:r", "B:r"]),
            // A letter outside ASCII belongs to the name.
            (
                "const { CAF\u{c9}, \u{dc}B = '\u{e4}' } = process.env",
                &["CAF\u{c9}:r", "\u{dc}B:rd"],
            ),
            // Not the environment as a whole.
            ("const { A } = process.env.B", &["B:r"]),
            ("const { A } = process.env[name]", &[]),
            ("const { A } = process.env?.B", &["B:r"]),
            ("const { length } = process.env\n  .B", &[]),
            ("if (a) { b } else { c = process.env }", &[]),
        ] {
            assert_eq!(uses(text), expected, "{text}");
        }
    }
}
