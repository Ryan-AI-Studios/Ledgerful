use regex::Regex;
use std::ops::Range;
use std::sync::LazyLock;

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
        r#"\b(?:process|import\.meta)\.env(?:\??\.([A-Za-z_$][A-Za-z0-9_$]*)|(?:\?\.)?\[\s*['"]([^'"]+)['"]\s*\])"#,
    )
    .unwrap()
});
/// `{ NAME, OTHER: alias } = process.env`, perhaps with a type.
static SCRIPT_ENV_LIST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{([^{}]*)\}\s*(?::[^=;{}]*)?=\s*(?:process|import\.meta)\.env\b").unwrap()
});

/// The environment variables that a script names, with the bytes of each place.
/// Every place is a read; one with a default or a write counts as that too.
pub fn script_env_vars(content: &str) -> Vec<(&str, ScriptEnvUse, Range<usize>)> {
    let mut found = Vec::new();
    for capture in SCRIPT_ENV.captures_iter(content) {
        let (Some(whole), Some(name)) = (capture.get(0), capture.get(1).or(capture.get(2))) else {
            continue;
        };
        let rest = &content[whole.end()..];
        // `process.env.hasOwnProperty(..)` is no variable.
        if capture.get(1).is_some() && rest.starts_with('(') {
            continue;
        }
        found.push((name.as_str(), ScriptEnvUse::Read, whole.range()));
        let next = rest.trim_start();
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
    for capture in SCRIPT_ENV_LIST.captures_iter(content) {
        let (Some(whole), Some(list)) = (capture.get(0), capture.get(1)) else {
            continue;
        };
        // `= process.env.NAME` takes a variable apart, not the environment.
        let rest = &content[whole.end()..];
        if ["?.", ".", "["].iter().any(|next| rest.starts_with(next)) {
            continue;
        }
        for (name, has_default, at) in destructured_names(list.as_str()) {
            let at = list.start() + at.start..list.start() + at.end;
            found.push((name, ScriptEnvUse::Read, at.clone()));
            if has_default {
                found.push((name, ScriptEnvUse::ReadWithDefault, at));
            }
        }
    }
    found
}

/// The keys of `A, B: alias, C = "x"`, whether each has a default, and its bytes.
fn destructured_names(list: &str) -> Vec<(&str, bool, Range<usize>)> {
    let mut names = Vec::new();
    let mut item = ListItem::default();
    let mut depth = 0usize;
    let mut quote = None;
    let mut chars = list.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if let Some(open) = quote {
            match c {
                '\\' => {
                    chars.next();
                }
                _ if c == open => quote = None,
                _ => {}
            }
            continue;
        }
        match c {
            '"' | '\'' | '`' => {
                quote = Some(c);
                item.see(at);
            }
            '/' if matches!(chars.peek(), Some((_, '/'))) => {
                while chars.next_if(|(_, c)| *c != '\n').is_some() {}
            }
            '/' if matches!(chars.peek(), Some((_, '*'))) => {
                chars.next();
                let mut last = ' ';
                for (_, c) in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
            }
            ',' if depth == 0 => {
                names.extend(std::mem::take(&mut item).finish(list, at));
            }
            '=' if depth == 0 => item.has_default = true,
            _ if c.is_whitespace() => {}
            _ => {
                item.see(at);
                match c {
                    '(' | '[' => depth += 1,
                    ')' | ']' => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
        }
    }
    names.extend(item.finish(list, list.len()));
    names
}

#[derive(Default)]
struct ListItem {
    start: Option<usize>,
    has_default: bool,
}

impl ListItem {
    fn see(&mut self, at: usize) {
        self.start.get_or_insert(at);
    }

    /// The key at the start of the item. `...rest` has none.
    fn finish(self, list: &str, end: usize) -> Option<(&str, bool, Range<usize>)> {
        let start = self.start?;
        let text = &list[start..end];
        let name = match text.chars().next()? {
            quote @ ('"' | '\'') => text[1..].split(quote).next()?,
            _ => {
                let len = text
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
                    .unwrap_or(text.len());
                &text[..len]
            }
        };
        let used = start + text.trim_end().len();
        (!name.is_empty()).then_some((name, self.has_default, start..used))
    }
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
            ("process.env.A ??= b", &["A:rdw"]),
            ("process.env.A &&= b", &["A:rw"]),
            ("process.env.A && b", &["A:r"]),
            // No name in the text.
            ("process.env[name] = b", &[]),
            ("process.env", &[]),
            ("process.env.hasOwnProperty('A')", &[]),
            ("process.environment.A", &[]),
            ("myprocess.env.A", &[]),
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
            // Not the environment as a whole.
            ("const { A } = process.env.B", &["B:r"]),
            ("const { A } = process.env[name]", &[]),
            ("const { A } = process.env?.B", &["B:r"]),
            ("if (a) { b } else { c = process.env }", &[]),
        ] {
            assert_eq!(uses(text), expected, "{text}");
        }
    }
}
