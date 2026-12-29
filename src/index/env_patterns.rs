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

/// How code uses an environment variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvUse {
    Read,
    ReadWithDefault,
    Write,
}

// --- TS/JS ---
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
pub fn script_env_vars(content: &str) -> Vec<(&str, EnvUse, Range<usize>)> {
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
        found.push((name.as_str(), EnvUse::Read, whole.range()));
        // The `!` of TypeScript, as in `process.env.A! || b`, but not `!=`.
        let next = match rest.strip_prefix('!') {
            Some(after) if !after.starts_with('=') => after.trim_start(),
            _ => rest.trim_start(),
        };
        let operator = whole.end() + (rest.len() - next.len());
        if next.starts_with("||") || next.starts_with("??") {
            let at = whole.start()..operator + 2;
            found.push((name.as_str(), EnvUse::ReadWithDefault, at));
        }
        let assigned = ["||", "??", "&&", "+"]
            .iter()
            .find_map(|prefix| next.strip_prefix(prefix))
            .unwrap_or(next);
        if assigned.starts_with('=') && !assigned.starts_with("==") && !assigned.starts_with("=>") {
            let at = whole.start()..operator + (next.len() - assigned.len()) + 1;
            found.push((name.as_str(), EnvUse::Write, at));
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
            found.push((name, EnvUse::Read, at.clone()));
            if has_default {
                found.push((name, EnvUse::ReadWithDefault, at));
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

// --- Python and Rust ---

/// `text` without the blanks, line ends and comments at its start. A `\` at the
/// end of a line counts as a blank.
fn skip_blanks(text: &str) -> &str {
    let mut rest = text.trim_start();
    while rest.starts_with(['#', '\\']) || rest.starts_with("//") {
        let Some(end) = rest.find('\n') else {
            return "";
        };
        rest = rest[end..].trim_start();
    }
    rest
}

/// The text behind `token`, when `text` goes on with it after blanks.
fn after<'a>(text: &'a str, token: &str) -> Option<&'a str> {
    skip_blanks(text).strip_prefix(token)
}

/// `text` without the blanks, line ends and `\` at its end.
fn trim_back(text: &str) -> &str {
    text.trim_end_matches(|c: char| c.is_whitespace() || c == '\\')
}

/// The code of the last line of `text` that has any, without its comment.
fn code_above(text: &str) -> Option<&str> {
    text.lines()
        .rev()
        .map(|line| trim_back(last_statement(line)))
        .find(|code| !code.is_empty())
}

/// What stands before the byte `at` in its own line. The line above says
/// nothing about a name: it can be a comment that ends with a full stop.
fn line_before(content: &str, at: usize) -> &str {
    let before = &content[..at];
    &before[before.rfind('\n').map_or(0, |end| end + 1)..]
}

/// The text behind `word`, when `text` goes on with that whole word.
fn after_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    after(text, word).filter(|rest| !rest.starts_with(is_name_char))
}

/// The text before `word`, when `text` ends with that whole word.
fn before_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    trim_back(text)
        .strip_suffix(word)
        .filter(|rest| !rest.ends_with(is_name_char))
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The content of the literal at the start of `text`, on one line and not
/// empty, and what follows it.
fn literal<'a>(text: &'a str, quotes: &[char]) -> Option<(&'a str, &'a str)> {
    let text = skip_blanks(text);
    let quote = text.chars().next().filter(|c| quotes.contains(c))?;
    let body = &text[1..];
    let end = body.find([quote, '\n'])?;
    let rest = body[end..].strip_prefix(quote)?;
    (end > 0).then_some((&body[..end], rest))
}

// --- Python ---

static PY_NAMES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(?:environ|getenv)\b").unwrap());
static PY_FROM_OS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[ \t]*from[ \t]+os[ \t]+import\b[ \t]*").unwrap());
static PY_IMPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[ \t]*import[ \t]+([^\n#;]*)").unwrap());

/// `environ = os.environ`, which names it as an import does.
static PY_ASSIGNED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^[ \t]*(\w+)[ \t]*=[ \t]*(\w+)\.(environ|getenv)[ \t]*(?:#[^\n]*)?\r?$")
        .unwrap()
});

/// What the imports of a file call `os`, and its `environ` and `getenv`.
struct PyImports<'a> {
    modules: Vec<&'a str>,
    /// The name in the file, and whether it is `environ` or `getenv`.
    bare: Vec<(&'a str, &'static str)>,
}

impl<'a> PyImports<'a> {
    fn of(content: &'a str) -> Self {
        let mut modules = vec!["os"];
        for capture in PY_IMPORT.captures_iter(content) {
            let Some(list) = capture.get(1) else { continue };
            for item in list.as_str().split(',') {
                let mut words = item.split_whitespace();
                if (words.next(), words.next()) == (Some("os"), Some("as")) {
                    modules.extend(words.next());
                }
            }
        }
        let mut bare = Vec::new();
        for found in PY_FROM_OS.find_iter(content) {
            let rest = &content[found.end()..];
            let list = match rest.strip_prefix('(') {
                Some(inner) => {
                    // Up to the `)` that no comment holds.
                    let mut end = 0;
                    for line in inner.split_inclusive('\n') {
                        let code = line.split('#').next().unwrap_or(line);
                        if let Some(close) = code.find(')') {
                            end += close;
                            break;
                        }
                        end += line.len();
                    }
                    &inner[..end]
                }
                None => {
                    // Up to the end of the line that no `\` goes on.
                    let mut end = 0;
                    for line in rest.split_inclusive('\n') {
                        end += line.len();
                        if !line.trim_end().ends_with('\\') {
                            break;
                        }
                    }
                    &rest[..end]
                }
            };
            let code = list
                .lines()
                .map(|line| line.split(['#', ';']).next().unwrap_or(line));
            for item in code.flat_map(|line| line.split(',')) {
                let mut words = item.split_whitespace().filter(|word| *word != "\\");
                let Some(imported) = words.next() else {
                    continue;
                };
                let alias = match (words.next(), words.next()) {
                    (Some("as"), Some(alias)) => Some(alias),
                    _ => None,
                };
                for original in ["environ", "getenv"] {
                    if imported == original || imported == "*" {
                        bare.push((alias.unwrap_or(original), original));
                    }
                }
            }
        }
        for capture in PY_ASSIGNED.captures_iter(content) {
            let (_, [name, module, item]) = capture.extract();
            if name == item && modules.contains(&module) {
                bare.push((
                    name,
                    if item == "getenv" {
                        "getenv"
                    } else {
                        "environ"
                    },
                ));
            }
        }
        Self { modules, bare }
    }
}

/// The environment variables that a Python file names, with the bytes of each
/// place. `environ` and `getenv` count behind `os`, and alone when the file
/// imports them from it.
pub fn python_env_vars(content: &str) -> Vec<(&str, EnvUse, Range<usize>)> {
    let mut found = Vec::new();
    // Every other name for them is given by an import that says one of these.
    if !content.contains("environ") && !content.contains("getenv") {
        return found;
    }
    let imports = PyImports::of(content);
    let aliases: Vec<String> = imports
        .bare
        .iter()
        .filter(|(name, original)| name != original)
        .map(|(name, _)| regex::escape(name))
        .collect();
    let with_aliases = (!aliases.is_empty())
        .then(|| Regex::new(&format!(r"\b(?:environ|getenv|{})\b", aliases.join("|"))).ok())
        .flatten();
    for name in with_aliases
        .as_ref()
        .unwrap_or(&PY_NAMES)
        .find_iter(content)
    {
        python_place(content, &imports, name.range(), &mut found);
    }
    found
}

/// The entries of one `environ` or `getenv` of the text.
fn python_place<'a>(
    content: &'a str,
    imports: &PyImports<'_>,
    at: Range<usize>,
    found: &mut Vec<(&'a str, EnvUse, Range<usize>)>,
) {
    let word = &content[at.clone()];
    // A dot before the name, but not the full stop of a comment above it.
    let own = line_before(content, at.start);
    let dotted = match own.trim() {
        "" => code_above(&content[..at.start - own.len()]).is_some_and(|c| c.ends_with('.')),
        own => own.ends_with('.'),
    };
    let owner = trim_back(&content[..at.start])
        .strip_suffix('.')
        .filter(|_| dotted);
    let (original, start) = match owner {
        Some(owner) => {
            let owner = trim_back(owner);
            let head = owner.trim_end_matches(is_name_char);
            // An other name of an import does not stand behind a dot.
            if !matches!(word, "environ" | "getenv")
                || !imports.modules.contains(&&owner[head.len()..])
            {
                return;
            }
            (word, head.len())
        }
        None => match imports.bare.iter().find(|(name, _)| *name == word) {
            Some((_, original)) => (*original, at.start),
            None => return,
        },
    };
    let rest = &content[at.end..];
    let mut add = |name, kind, from: usize, rest: &str| {
        found.push((name, kind, from..content.len() - rest.len()));
    };
    if original == "getenv" {
        if let Some((name, default, rest)) = after(rest, "(").and_then(python_arguments) {
            add(name, EnvUse::Read, start, rest);
            if default || after_word(rest, "or").is_some() {
                add(name, EnvUse::ReadWithDefault, start, rest);
            }
        }
        return;
    }
    if let Some((name, rest)) = after(rest, "[")
        .and_then(|rest| literal(rest, &['"', '\'']))
        .and_then(|(name, rest)| Some((name, after(rest, "]")?)))
    {
        let next = skip_blanks(rest);
        let augmented = ["+=", "-=", "|=", "&=", "^=", "*=", "/=", "%="]
            .iter()
            .any(|operator| next.starts_with(operator));
        let assigned = next.starts_with('=') && !next.starts_with("==");
        if assigned || is_deleted(&content[..start]) {
            add(name, EnvUse::Write, start, rest);
            return;
        }
        add(name, EnvUse::Read, start, rest);
        if augmented {
            add(name, EnvUse::Write, start, rest);
        }
        if after_word(rest, "or").is_some() {
            add(name, EnvUse::ReadWithDefault, start, rest);
        }
        return;
    }
    if let Some(call) = after(rest, ".") {
        let method = ["get", "setdefault", "pop"]
            .iter()
            .find_map(|method| Some((*method, after(after_word(call, method)?, "(")?)));
        let Some((method, (name, default, rest))) =
            method.and_then(|(method, open)| Some((method, python_arguments(open)?)))
        else {
            return;
        };
        add(name, EnvUse::Read, start, rest);
        if default || method == "setdefault" || after_word(rest, "or").is_some() {
            add(name, EnvUse::ReadWithDefault, start, rest);
        }
        if method != "get" {
            add(name, EnvUse::Write, start, rest);
        }
        return;
    }
    // `"NAME" in os.environ`, and `not in`.
    let Some(left) = before_word(&content[..start], "in") else {
        return;
    };
    let left = trim_back(before_word(left, "not").unwrap_or(left));
    let Some(quote) = left.chars().next_back().filter(|c| matches!(c, '"' | '\'')) else {
        return;
    };
    let body = &left[..left.len() - 1];
    let line = body.rfind('\n').map_or(0, |end| end + 1);
    let Some(open) = body[line..].rfind(quote) else {
        return;
    };
    let name = &body[line + open + 1..];
    if !name.is_empty() && starts_operand(&content[..line + open]) {
        found.push((name, EnvUse::Read, line + open..at.end));
    }
}

/// The literal name that the arguments behind `(` start with, whether a default
/// follows, and the text behind `)`.
fn python_arguments(text: &str) -> Option<(&str, bool, &str)> {
    let keyword = after_word(text, "key").and_then(|rest| after(rest, "="));
    let (name, rest) = literal(keyword.unwrap_or(text), &['"', '\''])?;
    if let Some(rest) = after(rest, ")") {
        return Some((name, false, rest));
    }
    let next = after(rest, ",")?;
    if let Some(rest) = after(next, ")") {
        return Some((name, false, rest));
    }
    // The end of the call, past the brackets and strings of the default.
    let end = code_end(next).unwrap_or(next.len());
    Some((name, true, next.get(end + 1..).unwrap_or_default()))
}

/// Where the bracket closes that is open before `text`. Looks at no more than
/// [`MAX_LIST_BYTES`].
fn code_end(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    let mut quote = None;
    let mut escaped = false;
    let mut comment = false;
    for (at, byte) in text.bytes().take(MAX_LIST_BYTES).enumerate() {
        match (quote, byte) {
            _ if comment => comment = byte != b'\n',
            _ if escaped => escaped = false,
            (None, b'#') => comment = true,
            (Some(_), b'\\') => escaped = true,
            (Some(open), _) if byte == open => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, b'(' | b'[' | b'{') => depth += 1,
            (None, b')' | b']' | b'}') => match depth.checked_sub(1) {
                Some(less) => depth = less,
                None => return Some(at),
            },
            (None, _) => {}
        }
    }
    None
}

/// Whether `del` of the same line takes what follows `before`.
fn is_deleted(before: &str) -> bool {
    after_word(last_statement(line_before(before, before.len())), "del").is_some_and(|between| {
        // Not the index of another target, as in `del a[os.environ["B"]]`.
        between.matches('[').count() == between.matches(']').count()
    })
}

/// What follows the last `;` or `:` of a line outside brackets and strings, up
/// to its comment.
fn last_statement(line: &str) -> &str {
    let mut start = 0;
    let mut depth = 0_usize;
    let mut quote = None;
    let mut escaped = false;
    for (at, byte) in line.bytes().enumerate() {
        match (quote, byte) {
            _ if escaped => escaped = false,
            (Some(_), b'\\') => escaped = true,
            (Some(open), _) if byte == open => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, b'(' | b'[' | b'{') => depth += 1,
            (None, b')' | b']' | b'}') => depth = depth.saturating_sub(1),
            (None, b';' | b':') if depth == 0 => start = at + 1,
            (None, b'#') => return &line[start..at],
            (None, _) => {}
        }
    }
    &line[start..]
}

/// Whether a literal behind `before` is the whole left side of an `in`, and not
/// the end of a longer one, as in `prefix + "_X" in os.environ`. A prefix such
/// as in `f"X"` also belongs to the literal.
fn starts_operand(before: &str) -> bool {
    const WORDS: [&str; 12] = [
        "if", "elif", "while", "and", "or", "not", "return", "assert", "else", "yield", "in", "is",
    ];
    let own = line_before(before, before.len());
    if !own.trim().is_empty() {
        let own = own.trim_end();
        return own.ends_with(['(', '[', '{', ',', ':', '=', ';', '<', '>'])
            || WORDS.iter().any(|word| before_word(own, word).is_some());
    }
    // The first one of its line: it goes on with the code above only behind an
    // operator or another literal.
    code_above(&before[..before.len() - own.len()]).is_none_or(|code| {
        !code.ends_with(['+', '-', '*', '/', '%', '|', '&', '^', '@', '~', '"', '\''])
    })
}

// --- Rust ---

/// The functions of `std::env` that name a variable.
const RUST_FUNCTIONS: [&str; 4] = ["var", "var_os", "set_var", "remove_var"];

static RUST_PLACES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"env!|env\s*::\s*(?:var_os|var|set_var|remove_var)\b").unwrap());
static RUST_USE_STD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\buse\s+(?:::)?std\s*::([^;]*);").unwrap());
static RUST_USE_TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\w+|[{},*]").unwrap());

/// What the `use std::..` of a file call the [`RUST_FUNCTIONS`].
fn rust_imports(content: &str) -> Vec<(&str, &'static str)> {
    let mut names = Vec::new();
    for capture in RUST_USE_STD.captures_iter(content) {
        let Some(tree) = capture.get(1) else { continue };
        // The segments of the path so far, and where each open `{` starts.
        let mut path: Vec<&str> = Vec::new();
        let mut open: Vec<usize> = Vec::new();
        let mut alias = None;
        let mut renames = false;
        let tokens = RUST_USE_TOKEN.find_iter(tree.as_str()).map(|t| t.as_str());
        for token in tokens.chain([","]) {
            match token {
                "as" => renames = true,
                "{" => open.push(path.len()),
                "," | "}" => {
                    let base = open.last().copied().unwrap_or(0);
                    if path.len() > base
                        && let ["env", item] = path[..]
                    {
                        for original in RUST_FUNCTIONS {
                            if item == original || item == "*" {
                                names.push((alias.unwrap_or(original), original));
                            }
                        }
                    }
                    path.truncate(base);
                    alias = None;
                    renames = false;
                    if token == "}" {
                        open.pop();
                        path.truncate(open.last().copied().unwrap_or(0));
                    }
                }
                _ if renames => alias = Some(token),
                _ => path.push(token),
            }
        }
    }
    names
}

/// The environment variables that a Rust file names, with the bytes of each
/// place. A function of `std::env` counts alone when the file imports it.
pub fn rust_env_vars(content: &str) -> Vec<(&str, EnvUse, Range<usize>)> {
    let mut found = Vec::new();
    for place in RUST_PLACES.find_iter(content) {
        let rest = &content[place.end()..];
        if place.as_str() == "env!" {
            // Also `option_env!`. A second argument is the message.
            let name = after(rest, "(").and_then(|rest| literal(rest, &['"']));
            if let Some((name, rest)) = name
                && let Some(rest) = after(rest, ")").or_else(|| after(rest, ","))
            {
                found.push((
                    name,
                    EnvUse::Read,
                    place.start()..content.len() - rest.len(),
                ));
            }
            continue;
        }
        let function = place.as_str().rsplit(|c| !is_name_char(c)).next();
        if let Some(function) = function {
            rust_call(content, function, place.range(), &mut found);
        }
    }
    let imports = rust_imports(content);
    if imports.is_empty() {
        return found;
    }
    let names: Vec<String> = imports
        .iter()
        .map(|(name, _)| regex::escape(name))
        .collect();
    let Ok(bare) = Regex::new(&format!(r"\b(?:{})\b", names.join("|"))) else {
        return found;
    };
    for place in bare.find_iter(content) {
        // Not a method, a path of another module or a definition.
        let before = line_before(content, place.start()).trim_end();
        if before.ends_with(['.', ':']) || before_word(before, "fn").is_some() {
            continue;
        }
        if let Some((_, function)) = imports.iter().find(|(name, _)| *name == place.as_str()) {
            rust_call(content, function, place.range(), &mut found);
        }
    }
    found
}

/// The entries of one call of a function of `std::env`.
fn rust_call<'a>(
    content: &'a str,
    function: &str,
    at: Range<usize>,
    found: &mut Vec<(&'a str, EnvUse, Range<usize>)>,
) {
    let name = after(&content[at.end..], "(").and_then(|rest| literal(rest, &['"']));
    let Some((name, rest)) = name else {
        return;
    };
    let writes = matches!(function, "set_var" | "remove_var");
    // `set_var` has a value behind the name, the others at most a comma.
    let closed = after(rest, ")").or_else(|| {
        let next = after(rest, ",")?;
        if function == "set_var" {
            Some(next)
        } else {
            after(next, ")")
        }
    });
    let Some(rest) = closed else {
        return;
    };
    let place = at.start..content.len() - rest.len();
    if writes {
        found.push((name, EnvUse::Write, place));
        return;
    }
    found.push((name, EnvUse::Read, place.clone()));
    if after(rest, ".").is_some_and(|method| method.trim_start().starts_with("unwrap_or")) {
        found.push((name, EnvUse::ReadWithDefault, place));
    }
}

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
                EnvUse::Read => 'r',
                EnvUse::ReadWithDefault => 'd',
                EnvUse::Write => 'w',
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

    /// The names of Python or Rust text, like [`uses`].
    fn letters(found: Vec<(&str, EnvUse, Range<usize>)>) -> Vec<String> {
        let mut names: Vec<(&str, String)> = Vec::new();
        for (name, kind, _) in found {
            let letter = match kind {
                EnvUse::Read => 'r',
                EnvUse::ReadWithDefault => 'd',
                EnvUse::Write => 'w',
            };
            match names.iter_mut().find(|(known, _)| *known == name) {
                Some((_, letters)) => letters.push(letter),
                None => names.push((name, letter.to_string())),
            }
        }
        names.iter().map(|(n, l)| format!("{n}:{l}")).collect()
    }

    #[test]
    fn python_names_its_environment_variables() {
        const IMPORTS: &str = "import os\nfrom os import environ, getenv\nimport sys, os as o\n";
        for (text, expected) in [
            ("os.environ[\"A\"]", &["A:r"][..]),
            ("os.environ.get('A')", &["A:r"]),
            ("os.environ.get(\"A\", f(1, \")\"))", &["A:rd"]),
            ("os.getenv(\"A\", \"x\")", &["A:rd"]),
            ("environ[\"A\"]", &["A:r"]),
            ("environ.get(\"A\")", &["A:r"]),
            ("environ.get(\"A\", \"x\")", &["A:rd"]),
            ("getenv(\"A\")", &["A:r"]),
            ("getenv(\"A\", \"x\")", &["A:rd"]),
            ("os.environ.get(\n    \"A\"\n)", &["A:r"]),
            ("os.getenv(\n    \"A\",\n)", &["A:r"]),
            ("os.environ.setdefault(\"A\", \"x\")", &["A:rdw"]),
            ("\"A\" in os.environ", &["A:r"]),
            ("if 'A' not in environ:", &["A:r"]),
            ("os.environ.pop(\"A\", None)", &["A:rdw"]),
            ("os.environ.pop(\"A\")", &["A:rw"]),
            ("o.environ[\"A\"]", &["A:r"]),
            ("os.getenv(key=\"A\")", &["A:r"]),
            ("os.environ[\"A\"] = \"1\"", &["A:w"]),
            ("x = os.environ[\"A\"] = \"1\"", &["A:w"]),
            ("os.environ[\"A\"] += \"1\"", &["A:rw"]),
            ("del os.environ[\"A\"]", &["A:w"]),
            ("del x[os.environ[\"A\"]]", &["A:r"]),
            ("if x: del os.environ[\"A\"]", &["A:w"]),
            ("x = \"a:\"; del os.environ[\"A\"], y", &["A:w"]),
            ("del x; y = os.environ[\"A\"]", &["A:r"]),
            ("x = os.environ[\"A\"]; del y", &["A:r"]),
            ("os.environ[\"A\"] == \"1\"", &["A:r"]),
            ("os.environ[\"A\"] != \"1\"", &["A:r"]),
            ("f(x=os.environ[\"A\"])", &["A:r"]),
            ("(y := os.environ[\"A\"])", &["A:r"]),
            ("os.environ.get(\"A\") or \"x\"", &["A:rd"]),
            ("os.environ[\"A\"] or \"x\"", &["A:rd"]),
            ("os.getenv(\"A\") orelse", &["A:r"]),
            // No name in the text, or not the environment.
            ("os.environ[name]", &[]),
            ("os.getenv(name, \"x\")", &[]),
            ("os.getenv(\"A\" + name)", &[]),
            ("os.getenv(f\"A{name}\")", &[]),
            ("os.getenv(other=\"A\")", &[]),
            ("os.environ.get(\"A\",\n    \"d\"\n)", &["A:rd"]),
            ("\"A\" in os.environ[\"B\"]", &["B:r"]),
            // Only a part of the name, or not one literal.
            ("if prefix + \"A\" in os.environ:", &[]),
            ("if \"a\" \"A\" in os.environ:", &[]),
            ("if (prefix +\n    \"A\" in os.environ):", &[]),
            ("if f\"A{x}\" in os.environ:", &[]),
            ("if \"A%s\" % x in os.environ:", &[]),
            ("x = y if \"A\" in os.environ else z", &["A:r"]),
            ("print(\"A\" in os.environ)", &["A:r"]),
            // The line above ends with a full stop or a comment.
            ("# Read it.\nenviron[\"A\"]", &["A:r"]),
            ("x = 1  # one.\ngetenv(\"A\")", &["A:r"]),
            ("(os\n    .environ[\"A\"])", &["A:r"]),
            ("(os.\n    environ[\"A\"])", &["A:r"]),
            ("x = os \\\n    .environ \\\n    [\"A\"]", &["A:r"]),
            ("os.environ[\"A\"] \\\n    = v", &["A:w"]),
            ("if x or \\\n    \"A\" in os.environ:", &["A:r"]),
            ("if \"A\" \\\n    not \\\n    in os.environ:", &["A:r"]),
            ("if prefix + \\\n    \"A\" in os.environ:", &[]),
            ("(request\n    .environ[\"A\"])", &[]),
            (
                "x = [\n    # The key.\n    \"A\" in os.environ,\n]",
                &["A:r"],
            ),
            ("if (  # a + b\n    \"A\" in os.environ):", &["A:r"]),
            ("if (prefix +  # note\n    \"A\" in os.environ):", &[]),
            ("os.environ.get(\n    \"A\",  # note)\n)", &["A:r"]),
            (
                "os.environ.get(\n    # The key.\n    \"A\", f(  # )\n    1))",
                &["A:rd"],
            ),
            ("x = [\n    \"A\" in os.environ,\n]", &["A:r"]),
            ("if (x and  # note\n    \"A\" in os.environ):", &["A:r"]),
            ("for name in os.environ:", &[]),
            ("request.environ.get(\"A\")", &[]),
            ("config.getenv(\"A\")", &[]),
        ] {
            let text = format!("{IMPORTS}{text}\n");
            assert_eq!(letters(python_env_vars(&text)), expected, "{text}");
        }
    }

    #[test]
    fn python_counts_a_bare_name_only_when_the_file_imports_it() {
        for (text, expected) in [
            (
                "def app(environ, start_response):\n    environ[\"A\"]\n    environ.get(\"B\")\n",
                &[][..],
            ),
            ("getenv(\"A\")\n\"B\" in environ\n", &[]),
            ("from config import environ\nenviron[\"A\"]\n", &[]),
            ("from os import path\ngetenv(\"A\")\n", &[]),
            (
                "import os\nenviron = os.environ\nenviron.get(\"A\")\n",
                &["A:r"],
            ),
            ("environ = request.environ\nenviron.get(\"A\")\n", &[]),
            (
                "from os import (\n    path,  # one)\n    getenv,\n)\ngetenv(\"A\")\n",
                &["A:r"],
            ),
            (
                "from os import getenv as read, environ as env\nread(\"A\")\nenv[\"B\"]\n",
                &["A:r", "B:r"],
            ),
            (
                "from os import path, \\\n    environ\nenviron[\"A\"]\n",
                &["A:r"],
            ),
            ("    from os import *\n    getenv(\"A\")\n", &["A:r"]),
        ] {
            assert_eq!(letters(python_env_vars(text)), expected, "{text}");
        }
    }

    #[test]
    fn rust_names_its_environment_variables() {
        for (text, expected) in [
            ("env::var(\"A\")", &["A:r"][..]),
            ("std::env::var_os(\"A\")", &["A:r"]),
            ("env!(\"A\")", &["A:r"]),
            ("env!(\"A\", \"set it\")", &["A:r"]),
            ("option_env!(\"A\")", &["A:r"]),
            ("env::var(\n    \"A\",\n)", &["A:r"]),
            ("env::var(\"A\")\n    .unwrap_or_default()", &["A:rd"]),
            ("env::var(\"A\").unwrap_or_else(f)", &["A:rd"]),
            ("env::set_var(\"A\", \"1\")", &["A:w"]),
            ("env::remove_var(\"A\")", &["A:w"]),
            ("use std::env::var;\nvar(\"A\")", &["A:r"]),
            // The line above ends with a full stop, a colon or `fn`.
            ("use std::env::var;\n// Read it.\nvar(\"A\")", &["A:r"]),
            ("use std::env::var;\n// The fn\nvar(\"A\")", &["A:r"]),
            ("use std::env::var;\n// Now:\nvar(\"A\")", &["A:r"]),
            (
                "std::env::var(\n    // The key.\n    \"A\", // note\n)",
                &["A:r"],
            ),
            (
                "use std::env::{self, var as read, remove_var};\nread(\"A\"); remove_var(\"B\")",
                &["A:r", "B:w"],
            ),
            ("use std::{fs, env::{var_os}};\nvar_os(\"A\")", &["A:r"]),
            ("use std::env::*;\nset_var(\"A\", \"1\")", &["A:w"]),
            // No name in the text, or another function.
            ("env::var(name)", &[]),
            ("env!(concat!(\"A\"))", &[]),
            ("var(\"A\")", &[]),
            ("use std::env;\nvar(\"A\")", &[]),
            ("use other::env::var;\nvar(\"A\")", &[]),
            ("use std::env::var;\nx.var(\"A\"); css::var(\"B\")", &[]),
            ("use std::env::var_os;\nvar(\"A\")", &[]),
        ] {
            assert_eq!(letters(rust_env_vars(text)), expected, "{text}");
        }
    }
}
