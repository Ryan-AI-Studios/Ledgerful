//! What a `go.mod` requires (0872), read as Go reads it.
//!
//! A `replace` of the required version is part of what is required. An
//! `exclude` alone changes nothing: a version that Go then chooses is in a
//! `require` line.

use super::{Declaration, Declarations, shown};
use crate::impact::packet::DependencyKind;
use std::collections::BTreeMap;

const VERBS: [&str; 10] = [
    "module",
    "go",
    "toolchain",
    "godebug",
    "require",
    "exclude",
    "replace",
    "retract",
    "tool",
    "ignore",
];

enum Token {
    /// A name, also one in quotes.
    Word(String),
    /// A bracket or a comma.
    Mark(char),
}

#[derive(Default)]
struct Lines {
    /// (module path, version, marked `// indirect`).
    required: Vec<(String, String, bool)>,
    /// (module path, the version when one is named) → what stands in for it.
    replaced: BTreeMap<(String, Option<String>), Replacement>,
}

#[derive(PartialEq, Eq)]
struct Replacement {
    /// As written. Never shown.
    written: String,
    shown: String,
}

/// `None` when a line cannot be read.
pub(super) fn go_declarations(text: &str) -> Option<Declarations> {
    let mut lines = Lines::default();
    let mut block: Option<String> = None;
    for line in text.trim_start_matches('\u{feff}').lines() {
        let (tokens, comment) = tokens(line)?;
        let Some(first) = tokens.first() else {
            continue;
        };
        if let Some(verb) = &block {
            if matches!(first, Token::Mark(')')) {
                if tokens.len() > 1 {
                    return None;
                }
                block = None;
            } else {
                lines.read(verb, &tokens, comment)?;
            }
            continue;
        }
        let Token::Word(verb) = first else {
            return None;
        };
        if !VERBS.contains(&verb.as_str()) {
            return None;
        }
        match &tokens[1..] {
            [Token::Mark('(')] => block = Some(verb.clone()),
            [Token::Mark('('), Token::Mark(')')] => {}
            arguments => lines.read(verb, arguments, comment)?,
        }
    }
    block.is_none().then(|| lines.declarations())
}

impl Lines {
    /// One line of `verb`.
    fn read(&mut self, verb: &str, arguments: &[Token], comment: &str) -> Option<()> {
        // `retract [v1.0.0, v1.1.0]` says nothing of a dependency.
        if verb == "retract" {
            return Some(());
        }
        let words = arguments
            .iter()
            .map(|token| match token {
                Token::Word(word) => Some(word.as_str()),
                Token::Mark(_) => None,
            })
            .collect::<Option<Vec<_>>>()?;
        match (verb, words.as_slice()) {
            ("require", &[path, version]) if is_module(path) && is_version(version) => {
                self.required
                    .push((path.to_string(), version.to_string(), is_indirect(comment)));
            }
            ("exclude", &[path, version]) if is_module(path) && is_version(version) => {}
            ("replace", words) => {
                let arrow = words.iter().position(|word| *word == "=>")?;
                let old = match words[..arrow] {
                    [path] if is_module(path) => (path.to_string(), None),
                    [path, version] if is_module(path) && is_version(version) => {
                        (path.to_string(), Some(version.to_string()))
                    }
                    _ => return None,
                };
                let new = match words[arrow + 1..] {
                    [folder] if is_folder(folder) => Replacement {
                        written: folder.to_string(),
                        shown: shown(folder),
                    },
                    [path, version] if is_module(path) && is_version(version) => Replacement {
                        written: format!("{path} {version}"),
                        shown: format!("{path} {version}"),
                    },
                    _ => return None,
                };
                // Go refuses two replacements of one module that differ.
                if let Some(other) = self.replaced.get(&old) {
                    return (*other == new).then_some(());
                }
                self.replaced.insert(old, new);
            }
            ("module" | "go" | "toolchain" | "godebug" | "tool" | "ignore", &[_]) => {}
            _ => return None,
        }
        Some(())
    }

    fn declarations(self) -> Declarations {
        let mut found = Declarations::new();
        for (path, version, indirect) in self.required {
            let replacement = self
                .replaced
                .get(&(path.clone(), Some(version.clone())))
                .or_else(|| self.replaced.get(&(path.clone(), None)));
            let mut settings = BTreeMap::from([("version".to_string(), version.clone())]);
            if indirect {
                settings.insert("indirect".to_string(), "true".to_string());
            }
            let requirement = match replacement {
                Some(new) => {
                    settings.insert("replace".to_string(), new.written.clone());
                    format!("{version} => {}", new.shown)
                }
                None => version,
            };
            found.entry(path).or_default().push(Declaration {
                kind: DependencyKind::Normal,
                place: "require".to_string(),
                requirement,
                settings,
            });
        }
        found
    }
}

/// The words and marks of a line, and the text of its `//` comment.
fn tokens(line: &str) -> Option<(Vec<Token>, &str)> {
    let is_space = |c: char| matches!(c, ' ' | '\t' | '\r');
    let is_mark = |c: char| matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | ',');
    let mut found = Vec::new();
    let mut rest = line;
    loop {
        rest = rest.trim_start_matches(is_space);
        if let Some(comment) = rest.strip_prefix("//") {
            return Some((found, comment));
        }
        let Some(first) = rest.chars().next() else {
            return Some((found, ""));
        };
        if is_mark(first) {
            found.push(Token::Mark(first));
            rest = &rest[1..];
        } else if first == '"' {
            let (word, after) = quoted(&rest[1..])?;
            found.push(Token::Word(word));
            rest = after;
        } else if first == '`' {
            let (word, after) = rest[1..].split_once('`')?;
            found.push(Token::Word(word.to_string()));
            rest = after;
        } else {
            let end = rest
                .char_indices()
                .find(|&(at, c)| is_space(c) || is_mark(c) || rest[at..].starts_with("//"))
                .map_or(rest.len(), |(at, _)| at);
            let (word, after) = rest.split_at(end);
            // `go.mod` has no `/* */` comments.
            if word.contains("/*") {
                return None;
            }
            found.push(Token::Word(word.to_string()));
            rest = after;
        }
    }
}

/// The text up to the closing quote, and what follows it. Of the escapes only
/// `\\` and `\"` are read.
fn quoted(text: &str) -> Option<(String, &str)> {
    let mut word = String::new();
    let mut chars = text.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Some((word, &text[at + 1..])),
            '\\' => match chars.next()?.1 {
                escaped @ ('\\' | '"') => word.push(escaped),
                _ => return None,
            },
            _ => word.push(c),
        }
    }
    None
}

/// The characters of a module path. No user, password or query has a place in
/// one, so it can be shown.
fn is_module(path: &str) -> bool {
    !path.is_empty()
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~' | '/'))
}

fn is_version(version: &str) -> bool {
    version
        .strip_prefix('v')
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '+'))
}

/// Whether Go reads the right side of a `replace` without a version as a folder.
fn is_folder(path: &str) -> bool {
    let drive = path.as_bytes();
    path == "."
        || path == ".."
        || ["./", "../", "/", ".\\", "..\\", "\\"]
            .iter()
            .any(|start| path.starts_with(start))
        || (drive.len() >= 2 && drive[0].is_ascii_alphabetic() && drive[1] == b':')
}

fn is_indirect(comment: &str) -> bool {
    let mut words = comment.split_whitespace();
    matches!(
        (words.next(), words.next()),
        (Some("indirect"), None) | (Some("indirect;"), Some(_))
    )
}
