//! 0826: a second reading of TypeScript and JavaScript that the grammar reads
//! as a syntax error.
//!
//! `tree-sitter-typescript` 0.23.2 has no rule for some ordinary forms: a bare
//! `&` in JSX, `export type * from`, a list or type arguments behind
//! `import("./x").Row`, `typeof import(..)` as a type argument of a call, and
//! the variance marks `in` and `out`. One such form costs a file every check
//! that needs a sure reading. The text is then read again with the form
//! replaced by neutral bytes: the same length and the same line breaks, so
//! every node of the second tree names its place in the original text.
//!
//! A replacement is made only where the form is complete and an error of the
//! tree in hand touches it. The second tree is handed out only when it has no
//! error at all and each replaced byte is what it was meant to be: a `|` of a
//! union of types, a `[` of a tuple type, or a bare `&` in markup. So an
//! expression stays the error that it is.

use super::{MAX_DEPTH, MAX_KEPT_TEXT, is_deeper_than};
use regex::bytes::Regex;
use std::sync::LazyLock;
use tree_sitter::{Language, Node, Parser, Tree};

/// How often a text is read again. A round follows the errors of the tree
/// before it, so a later round finds a form that an earlier error had hidden.
/// Error recovery can hide an `&` behind another, so the last round looks at
/// each `&` of a TSX text of up to [`MAX_KEPT_TEXT`]; a longer one is mostly
/// generated code. A round without a new replacement ends it: a text costs at
/// most this many further parses, and none when nothing in it is replaced.
const MAX_ROUNDS: usize = 3;

/// How many `&` are looked at in one round.
const MAX_AMPERSANDS: usize = 4096;

/// How far the closing parenthesis of a type is searched.
const MAX_BRACKETS: usize = 2000;

/// The longest JSX tag in which an `&` is searched in an attribute.
const MAX_TAG: usize = 4096;

/// How many of `{`, `}`, `<` and `>` are passed to find the `<` of a tag.
const MAX_MARKS: usize = 64;

/// White space or a comment.
const GAP: &str = r"(?:\s|/\*(?s:.*?)\*/|//[^\n]*\n)";

/// `export type *`, with `type` as the group.
static TYPE_STAR: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(&format!(r"(?-u)\bexport{GAP}+(type){GAP}*\*")).ok());

/// `import("./x")` with the names behind it as the group.
static IMPORT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?-u)\bimport\s*\(\s*(?:"[^"\n\\]*"|'[^'\n\\]*')\s*\)"#,
        r"((?:\s*\.\s*[A-Za-z_$][A-Za-z0-9_$]*)*)",
    ))
    .ok()
});

/// `<in T`, `, out T` and `const in out T`, with the marks and the name behind
/// them as the groups.
static VARIANCE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?-u)(?:[<,]|\bconst\b){GAP}*(in{GAP}+out|in|out){GAP}+([A-Za-z_$][A-Za-z0-9_$]*)"
    ))
    .ok()
});

/// The tree of `text` with the forms replaced, if `first`, which has an error,
/// is of a TypeScript grammar and the new tree has none.
pub(super) fn read(parser: &mut Parser, text: &[u8], first: &Tree) -> Option<Tree> {
    let language: Language = (*parser.language()?).clone();
    let tsx_grammar: Language = tree_sitter_typescript::LANGUAGE_TSX.into();
    let ts_grammar: Language = tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into();
    let tsx = language == tsx_grammar;
    if !tsx && language != ts_grammar {
        return None;
    }
    let mut current = text.to_vec();
    let mut tree = first.clone();
    for round in 1..=MAX_ROUNDS {
        let faults = faults(&tree);
        // The last round of TSX looks further.
        let near = (round < MAX_ROUNDS || !tsx)
            .then(|| neutral(&current, &faults, tsx, Reach::Errors))
            .flatten();
        let next = match near {
            Some(next) => next,
            None if tsx && text.len() <= MAX_KEPT_TEXT => {
                neutral(&current, &faults, tsx, Reach::Text)?
            }
            None => return None,
        };
        if !same_shape(text, &next) {
            return None;
        }
        let second = parser.parse(&next, None)?;
        if !second.root_node().has_error() {
            let good = !is_deeper_than(&second, MAX_DEPTH) && holds(&second, text, &next);
            return good.then_some(second);
        }
        current = next;
        tree = second;
    }
    None
}

/// The same length, with the line breaks at the same places.
fn same_shape(text: &[u8], other: &[u8]) -> bool {
    text.len() == other.len()
        && text
            .iter()
            .zip(other)
            .all(|(a, b)| (*a == b'\n') == (*b == b'\n'))
}

/// An `ERROR` or missing node.
struct Fault {
    start: usize,
    end: usize,
    /// Directly in a string.
    in_string: bool,
    /// Directly in a JSX element.
    in_element: bool,
    in_type_parameters: bool,
}

/// The faults of a tree in the order of the text. They do not overlap.
fn faults(tree: &Tree) -> Vec<Fault> {
    let mut found = Vec::new();
    let mut cursor = tree.walk();
    let mut nodes = vec![(tree.root_node(), "", false)];
    while let Some((node, parent, inside)) = nodes.pop() {
        if node.is_error() || node.is_missing() {
            found.push(Fault {
                start: node.start_byte(),
                end: node.end_byte(),
                in_string: parent == "string",
                in_element: parent == "jsx_element",
                in_type_parameters: inside,
            });
            continue;
        }
        let kind = node.kind();
        let inside = inside || matches!(kind, "type_parameters" | "type_parameter");
        nodes.extend(
            node.children(&mut cursor)
                .filter(|child| child.has_error() || child.is_missing())
                .map(|child| (child, kind, inside)),
        );
    }
    found.sort_unstable_by_key(|fault| (fault.start, fault.end));
    found
}

/// Which `&` of a TSX text are looked at.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// Those at an error and in the text run that goes on from it.
    Errors,
    /// Every one.
    Text,
}

/// `text` with the forms at `faults` replaced. `None` when nothing is replaced.
fn neutral(text: &[u8], faults: &[Fault], tsx: bool, reach: Reach) -> Option<Vec<u8>> {
    let mut rewrite = Rewrite {
        text,
        faults,
        out: text.to_vec(),
    };
    rewrite.type_stars();
    rewrite.import_types();
    rewrite.variance();
    if tsx {
        rewrite.ampersands(reach);
    }
    (rewrite.out != text).then_some(rewrite.out)
}

/// The bytes that end a run of JSX text.
fn is_mark(byte: u8) -> bool {
    matches!(byte, b'{' | b'}' | b'<' | b'>')
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || !byte.is_ascii()
}

struct Rewrite<'a> {
    text: &'a [u8],
    faults: &'a [Fault],
    out: Vec<u8>,
}

impl Rewrite<'_> {
    fn byte(&self, at: usize) -> Option<u8> {
        self.text.get(at).copied()
    }

    fn byte_before(&self, at: usize) -> Option<u8> {
        self.byte(at.checked_sub(1)?)
    }

    /// The first byte at or behind `at` that is no white space.
    fn skip_space(&self, mut at: usize) -> usize {
        while self.byte(at).is_some_and(|byte| byte.is_ascii_whitespace()) {
            at += 1;
        }
        at
    }

    /// Where the white space in front of `at` begins.
    fn space_before(&self, mut at: usize) -> usize {
        while self
            .byte_before(at)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            at -= 1;
        }
        at
    }

    /// Whether a fault overlaps or meets `start..end`.
    fn touches(&self, start: usize, end: usize) -> bool {
        let at = self.faults.partition_point(|fault| fault.end < start);
        self.faults.get(at).is_some_and(|fault| fault.start <= end)
    }

    fn touches_type_parameters(&self, start: usize, end: usize) -> bool {
        let at = self.faults.partition_point(|fault| fault.end < start);
        self.faults
            .iter()
            .skip(at)
            .take_while(|fault| fault.start <= end)
            .any(|fault| fault.in_type_parameters)
    }

    fn set(&mut self, at: usize, byte: u8) {
        if let Some(found) = self.out.get_mut(at) {
            *found = byte;
        }
    }

    /// Spaces, but the line breaks stay.
    fn blank(&mut self, start: usize, end: usize) {
        for byte in self.out.iter_mut().take(end).skip(start) {
            if !matches!(*byte, b'\n' | b'\r') {
                *byte = b' ';
            }
        }
    }

    /// `export type * from` is read as `export * from`.
    fn type_stars(&mut self) {
        let Some(pattern) = TYPE_STAR.as_ref() else {
            return;
        };
        for found in pattern.captures_iter(self.text) {
            let (Some(all), Some(word)) = (found.get(0), found.get(1)) else {
                continue;
            };
            if self.touches(word.start(), all.end()) {
                self.blank(word.start(), word.end());
            }
        }
    }

    /// What stands around `import("./x")` in a type. The `import(..)` itself
    /// stays, so what it says about files is read as in a type that the
    /// grammar knows.
    fn import_types(&mut self) {
        let Some(pattern) = IMPORT.as_ref() else {
            return;
        };
        for found in pattern.captures_iter(self.text) {
            let (Some(all), Some(names)) = (found.get(0), found.get(1)) else {
                continue;
            };
            if matches!(self.byte_before(all.start()), Some(b'.' | b'$')) {
                continue;
            }
            if !self.call_type_argument(all.start(), all.end()) && !names.is_empty() {
                self.suffix(all.start(), names.start(), all.end());
                self.parentheses(all.start());
            }
        }
    }

    /// `f<typeof import("./x")>(a)` is read as `f(typeof import("./x"), a)`: the
    /// same call with the same ends, and the import stays. Behind the import a
    /// list is taken too, as in `f<import("./x").Row[] | null>(a)`: each `[]`
    /// becomes `|0`, which is read in an argument and covers the same text.
    /// Says whether it replaced.
    fn call_type_argument(&mut self, start: usize, end: usize) -> bool {
        let mut before = self.space_before(start);
        if self
            .text
            .get(..before)
            .is_some_and(|head| head.ends_with(b"typeof"))
        {
            before = self.space_before(before.saturating_sub(b"typeof".len()));
        }
        let Some(open) = before.checked_sub(1) else {
            return false;
        };
        // `f<`, not `a < import(..)`.
        if self.byte(open) != Some(b'<') || !self.byte_before(open).is_some_and(is_word) {
            return false;
        }
        let mut lists = Vec::new();
        let mut at = end;
        while self.byte(at) == Some(b'[') && self.byte(at + 1) == Some(b']') {
            lists.push(at);
            at += 2;
        }
        let mut close = self.skip_space(at);
        // `| null` and `| undefined`.
        while !lists.is_empty() && self.byte(close) == Some(b'|') {
            let mut word = self.skip_space(close + 1);
            while self.byte(word).is_some_and(is_word) {
                word += 1;
            }
            close = self.skip_space(word);
        }
        if self.byte(close) != Some(b'>') {
            return false;
        }
        let call = self.skip_space(close + 1);
        if self.byte(call) != Some(b'(') || !self.touches(open, call + 1) {
            return false;
        }
        self.set(open, b'(');
        self.set(close, b',');
        self.set(call, b' ');
        for list in lists {
            self.set(list, b'|');
            self.set(list + 1, b'0');
        }
        true
    }

    /// The `)` that closes the `(` at `open`, when no comma stands directly
    /// between them.
    fn closing(&self, open: usize) -> Option<usize> {
        let limit = self.text.len().min(open + MAX_BRACKETS);
        let (mut depth, mut braces) = (0_i32, 0_i32);
        let mut at = open;
        while at < limit {
            match self.byte(at)? {
                quote @ (b'"' | b'\'' | b'`') => {
                    at += 1;
                    while at < limit && self.byte(at) != Some(quote) {
                        at += if self.byte(at) == Some(b'\\') { 2 } else { 1 };
                    }
                }
                byte @ (b'<' | b'(' | b'[' | b'{') => {
                    depth += 1;
                    braces += i32::from(byte == b'{');
                }
                // The arrow of a function type closes nothing.
                b'>' if self.byte_before(at) == Some(b'=') => {}
                byte @ (b'>' | b')' | b']' | b'}') => {
                    depth -= 1;
                    braces -= i32::from(byte == b'}');
                    if depth == 0 {
                        return (byte == b')').then_some(at);
                    }
                }
                b',' if depth == 1 => return None,
                b';' if braces == 0 => return None,
                _ => {}
            }
            at += 1;
        }
        None
    }

    /// `import("./x").Row[]` and `.Row<A, B>`. The grammar reads `Row[]` and
    /// `Row<A, B>`, only not behind `import(..).`. That `.` becomes `|`, so the
    /// type is read as a union of the import and what was behind the dot, and
    /// every node still covers its whole text.
    fn suffix(&mut self, start: usize, names: usize, end: usize) {
        let mut at = end;
        while matches!(self.byte(at), Some(b' ' | b'\t')) {
            at += 1;
        }
        match self.byte(at) {
            Some(b'[') => {}
            // `a.b < c` is a comparison.
            Some(b'<')
                if at == end
                    || !self
                        .byte(at + 1)
                        .is_some_and(|byte| byte.is_ascii_whitespace()) => {}
            _ => return,
        }
        if self.touches(start, at + 1) {
            // The names begin with the dot, behind white space at most.
            self.set(self.skip_space(names), b'|');
        }
    }

    /// The grammar reads no type in parentheses that begins with `import(`. It
    /// reads the same type in `[ ]`, as a tuple of it.
    fn parentheses(&mut self, start: usize) {
        let Some(open) = self.space_before(start).checked_sub(1) else {
            return;
        };
        // Not the parentheses of a call or of `if`.
        let before = self.byte_before(self.space_before(open));
        if self.byte(open) != Some(b'(') || !before.is_some_and(|byte| b":|&<,=([".contains(&byte))
        {
            return;
        }
        let Some(close) = self.closing(open) else {
            return;
        };
        let next = self.skip_space(close + 1);
        if self.byte(next) == Some(b'=') && self.byte(next + 1) == Some(b'>') {
            return;
        }
        let mut last = close;
        while self.byte(last + 1) == Some(b'[') && self.byte(last + 2) == Some(b']') {
            last += 2;
        }
        if self.touches(open, last + 1) {
            self.set(open, b'[');
            self.set(close, b']');
        }
    }

    /// `in` and `out` in front of the name of a type parameter.
    fn variance(&mut self) {
        let Some(pattern) = VARIANCE.as_ref() else {
            return;
        };
        for found in pattern.captures_iter(self.text) {
            let (Some(all), Some(marks), Some(name)) = (found.get(0), found.get(1), found.get(2))
            else {
                continue;
            };
            // `out in T` is wrong and stays so.
            if matches!(name.as_bytes(), b"in" | b"out") {
                continue;
            }
            if self.touches_type_parameters(marks.start(), all.end()) {
                self.blank(marks.start(), marks.end());
            }
        }
    }

    /// A bare `&` in the text of JSX or in an attribute string becomes `_`.
    fn ampersands(&mut self, reach: Reach) {
        let (text, faults) = (self.text, self.faults);
        let mut marks: Option<Vec<usize>> = None;
        let whole = [Fault {
            start: 0,
            end: text.len(),
            in_string: false,
            in_element: false,
            in_type_parameters: false,
        }];
        let faults = if reach == Reach::Text {
            whole.as_slice()
        } else {
            faults
        };
        let (mut seen, mut done) = (0_usize, 0_usize);
        // Whether the run behind the mark of that number is JSX text.
        let mut run: Option<(usize, bool)> = None;
        for fault in faults {
            let from = done.max(fault.start.saturating_sub(1));
            // A run that an earlier fault went through is not walked again.
            let mut to = text.len().min(fault.end + 1).max(done);
            while self.byte(to).is_some_and(|byte| !is_mark(byte)) {
                to += 1;
            }
            for at in from..to {
                done = at + 1;
                if self.byte(at) != Some(b'&') || self.is_entity(at) {
                    continue;
                }
                seen += 1;
                if seen > MAX_AMPERSANDS {
                    return;
                }
                // `&&` and `&=` are code, unless the error is in an element.
                let operator = self.byte_before(at) == Some(b'&')
                    || matches!(self.byte(at + 1), Some(b'&' | b'='));
                if operator && reach == Reach::Errors && !fault.in_element {
                    continue;
                }
                if !fault.in_string {
                    let marks = marks.get_or_insert_with(|| {
                        text.iter()
                            .enumerate()
                            .filter(|&(_, &byte)| is_mark(byte))
                            .map(|(at, _)| at)
                            .collect()
                    });
                    let k = marks.partition_point(|&mark| mark < at);
                    let in_text = match run {
                        Some((of, in_text)) if of == k => in_text,
                        _ => self.in_jsx_text(marks, k),
                    };
                    run = Some((k, in_text));
                    if !in_text && !self.in_attribute(marks, at) {
                        continue;
                    }
                }
                self.set(at, b'_');
            }
        }
    }

    /// Whether the `;` at `at` ends an entity.
    fn ends_entity(&self, at: usize) -> bool {
        let mut start = at;
        while self
            .byte_before(start)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'#')
        {
            start -= 1;
        }
        start
            .checked_sub(1)
            .is_some_and(|amp| self.byte(amp) == Some(b'&') && self.is_entity(amp))
    }

    /// `&amp;`, `&#123;` and the like.
    fn is_entity(&self, at: usize) -> bool {
        let mut start = at + 1;
        if self.byte(start) == Some(b'#') {
            start += 1;
        }
        let mut end = start;
        while self
            .byte(end)
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        {
            end += 1;
        }
        end > start && self.byte(end) == Some(b';')
    }

    /// Whether the `<` at `open` begins a tag and not type arguments.
    fn is_tag(&self, open: usize) -> bool {
        match self.byte(open + 1) {
            Some(b'/' | b'>') => true,
            Some(next) => {
                next.is_ascii_alphabetic() && !self.byte_before(open).is_some_and(is_word)
            }
            None => false,
        }
    }

    /// Behind a tag or `}` and in front of a tag or `{`: the run that ends at
    /// the mark of number `k`.
    fn in_jsx_text(&self, marks: &[usize], k: usize) -> bool {
        let (Some(before), Some(&next)) = (k.checked_sub(1), marks.get(k)) else {
            return false;
        };
        let Some(&previous) = marks.get(before) else {
            return false;
        };
        if !matches!(self.byte(next), Some(b'<' | b'{')) {
            return false;
        }
        let closes = self.byte(next) == Some(b'<') && self.byte(next + 1) == Some(b'/');
        // Behind `}`, code up to the next `{` nearly always has a `;` or `=`
        // that ends no entity. No code stands in front of a closing tag.
        if self.byte(previous) == Some(b'}') {
            return closes
                || (previous + 1..next).all(|at| match self.byte(at) {
                    Some(b'=') => false,
                    Some(b';') => self.ends_entity(at),
                    _ => true,
                });
        }
        if self.byte(previous) != Some(b'>')
            || self.byte_before(previous) == Some(b'=')
            || self.byte(previous + 1) == Some(b'=')
        {
            return false;
        }
        if self.byte_before(previous) == Some(b'/') {
            return true;
        }
        marks
            .iter()
            .take(before)
            .rev()
            .take(MAX_MARKS)
            .find(|&&mark| self.byte(mark) == Some(b'<'))
            .is_some_and(|&open| closes || self.is_tag(open))
    }

    /// In a quoted value behind `=` of the tag that is open at `at`.
    fn in_attribute(&self, marks: &[usize], at: usize) -> bool {
        let k = marks.partition_point(|&mark| mark < at);
        let open = marks
            .iter()
            .take(k)
            .rev()
            .take(MAX_MARKS)
            .find(|&&mark| self.byte(mark) == Some(b'<'));
        let Some(&open) = open else {
            return false;
        };
        if at - open > MAX_TAG || !self.is_tag(open) || self.byte(open + 1) == Some(b'/') {
            return false;
        }
        let mut quote = None;
        let mut attribute = false;
        let mut braces = 0_i32;
        let mut last = b'<';
        for i in open + 1..at {
            let Some(byte) = self.byte(i) else {
                return false;
            };
            match (quote, byte) {
                (Some(open_quote), _) if byte == open_quote => quote = None,
                (Some(_), _) => {}
                (None, b'"' | b'\'') => {
                    quote = Some(byte);
                    attribute = last == b'=' && braces == 0;
                }
                (None, b'{') => braces += 1,
                (None, b'}') => braces -= 1,
                (None, b'>') if braces == 0 && self.byte_before(i) != Some(b'=') => return false,
                (None, _) => {}
            }
            if !byte.is_ascii_whitespace() {
                last = byte;
            }
        }
        quote.is_some() && attribute
    }
}

/// The name in the opening or closing tag of `element`. A fragment has none.
fn tag_name<'t>(element: Node, tag: &str, text: &'t [u8]) -> Option<&'t [u8]> {
    let name = element
        .child_by_field_name(tag)?
        .child_by_field_name("name")?;
    text.get(name.byte_range())
}

/// Whether each replaced byte is what it was replaced for: a `.` became the `|`
/// of a union type, a `(` the `[` of a tuple type, and a `&` is JSX text or in
/// an attribute string. In a comment or a string the first two say nothing, and
/// the readers cut their text from the original. The grammar also does not
/// compare the names of the two tags of an element, so that is done here.
fn holds(tree: &Tree, original: &[u8], read: &[u8]) -> bool {
    let replaced: Vec<(usize, u8)> = original
        .iter()
        .zip(read)
        .enumerate()
        .filter(|&(_, pair)| matches!(pair, (b'&', b'_') | (b'.', b'|') | (b'(', b'[')))
        .map(|(at, (&was, _))| (at, was))
        .collect();
    let mut held = vec![false; replaced.len()];
    let mut cursor = tree.walk();
    let mut nodes = vec![(tree.root_node(), false)];
    while let Some((node, inside)) = nodes.pop() {
        let kind = node.kind();
        // Which replaced bytes this node, as a whole, may hold.
        let markup = kind == "jsx_text" || (inside && kind == "string");
        let quiet = matches!(kind, "comment" | "string_fragment" | "regex_pattern");
        if markup || quiet {
            let from = replaced.partition_point(|&(at, _)| at < node.start_byte());
            for (&(at, was), held) in replaced.iter().zip(&mut held).skip(from) {
                if at >= node.end_byte() {
                    break;
                }
                *held |= markup || was != b'&';
            }
        }
        let token = match kind {
            "union_type" => Some(("|", b'.')),
            "tuple_type" => Some(("[", b'(')),
            _ => None,
        };
        if let Some((token, wanted)) = token {
            for child in node
                .children(&mut cursor)
                .filter(|child| child.kind() == token)
            {
                if let Ok(found) = replaced.binary_search_by_key(&child.start_byte(), |&(at, _)| at)
                    && replaced.get(found).is_some_and(|&(_, was)| was == wanted)
                    && let Some(held) = held.get_mut(found)
                {
                    *held = true;
                }
            }
        }
        if kind == "jsx_element"
            && tag_name(node, "open_tag", original) != tag_name(node, "close_tag", original)
        {
            return false;
        }
        let inside = match kind {
            "jsx_attribute" => true,
            "jsx_expression" => false,
            _ => inside,
        };
        nodes.extend(node.children(&mut cursor).map(|child| (child, inside)));
    }
    held.into_iter().all(|held| held)
}

#[cfg(test)]
#[path = "second_reading_tests.rs"]
mod tests;
