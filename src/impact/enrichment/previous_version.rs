//! Read the previous version of each changed file once, for every provider that
//! compares with it. Uses `gix` only (0088 §2.3).

use crate::git::blob::read_blob_at;
use crate::impact::packet::{
    AnalysisStatus, ChangedFile, FileBasis, ImpactPacket, PreviousContent, SymbolChange,
    SymbolComparison, counterpart_key, is_test_twin, primary_changes, symbol_id,
};
use crate::index::entrypoint::mark_own_entrypoints;
use crate::index::languages;
use crate::index::languages::python::KEPT_BY_DECORATOR;
use crate::index::languages::rust::reexports::Reexport;
use crate::index::resolve::{Family, file_family};
use crate::index::resolve::{META_CALL_MODULE, META_CALL_PARAMS, META_CALL_SCOPE, META_MOD_FILE};
use crate::index::symbols::{Symbol, SymbolKind};
use crate::index::test_mapping::is_test_path;
use crate::util::fs::{decode_bytes_with_encoding, read_to_string_with_encoding};
use std::collections::{BTreeMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

/// Fill `packet.change_basis.files`. Does nothing when already filled.
pub(crate) fn load(project_root: &Path, packet: &mut ImpactPacket) {
    if packet.change_basis.files.is_some() {
        return;
    }

    let repo = crate::git::repo::open_repo(project_root).ok();
    let base = packet.change_basis.base_commit.as_deref();
    // A range run without its base must not fall back to HEAD, which already
    // holds the change.
    let base_missing =
        base.is_none() && matches!(packet.analysis_mode.as_str(), "base_ref" | "range");
    let head = packet.change_basis.head_commit.as_deref();
    // Prospective paths have no edit to compare.
    let comparable = packet.analysis_mode != "prospective";

    let mut files = BTreeMap::new();
    for change in primary_changes(&packet.changes) {
        // For renames, the previous content lives at old_path.
        let old_path = change.old_path.as_deref().unwrap_or(change.path.as_path());
        let other_side_on_disk = match (head, repo.as_ref()) {
            (Some(head), Some(repo)) => !disk_holds(repo, head, project_root, &change.path),
            (Some(_), None) => true,
            (None, _) => false,
        };
        let previous = if change.status == "Added" {
            PreviousContent::Absent
        } else if base_missing || other_side_on_disk {
            PreviousContent::Unknown
        } else {
            repo.as_ref()
                .and_then(|repo| read_blob_at(repo, base, old_path))
                .and_then(|bytes| decode_bytes_with_encoding(&bytes).ok())
                .map_or(PreviousContent::Unknown, PreviousContent::Text)
        };

        let mut previous_symbols = None;
        let mut comparison = SymbolComparison::default();
        let unreadable_now = matches!(
            change.analysis_status.symbols,
            AnalysisStatus::ReadFailed | AnalysisStatus::ExtractionFailed
        );
        // A new file is compared with an empty one.
        let previous_text = match &previous {
            PreviousContent::Text(text) => Some(text.as_str()),
            PreviousContent::Absent => Some(""),
            PreviousContent::Unknown => None,
        };
        let deleted = change.status == "Deleted";
        if let Some(text) = previous_text
            && (change.symbols.is_some() || unreadable_now || deleted)
        {
            let parsed = languages::parse_symbols(old_path, text)
                .ok()
                .flatten()
                .map(|symbols| {
                    let mut symbols = languages::split_reexports(old_path, text, symbols);
                    // As the current version is read, so that a removed one is named.
                    mark_own_entrypoints(old_path, text, &mut symbols);
                    symbols
                });
            if comparable && let Some(symbols) = &parsed {
                comparison = match &change.symbols {
                    Some(current) => compare_with_worktree(
                        project_root,
                        change,
                        old_path,
                        text,
                        symbols,
                        current,
                    ),
                    None if deleted => all_removed(symbols),
                    None => nothing_to_compare(symbols),
                };
            }
            if matches!(previous, PreviousContent::Text(_)) {
                previous_symbols = parsed;
            }
        }

        files.insert(
            change.path.clone(),
            FileBasis {
                previous,
                other_on_disk: other_side_on_disk,
                previous_symbols,
                comparison,
            },
        );
    }

    forget_moved(packet, &mut files);
    packet.change_basis.files = Some(files);
}

/// The file is gone, and everything it had with it.
fn all_removed(previous: &[Symbol]) -> SymbolComparison {
    let callables: Vec<Symbol> = previous
        .iter()
        .filter(|s| is_callable(s))
        .cloned()
        .collect();
    SymbolComparison {
        missing: callables
            .iter()
            .filter(|s| is_surface(s))
            .cloned()
            .collect(),
        removal_proven: true,
        removed_callables: callables,
        removed_classes: previous.iter().filter(|s| is_class(s)).cloned().collect(),
        ..SymbolComparison::default()
    }
}

/// A function or class that a changed file gained is not removed from where it
/// was.
fn forget_moved(packet: &ImpactPacket, files: &mut BTreeMap<PathBuf, FileBasis>) {
    let mut gained = HashSet::new();
    for change in primary_changes(&packet.changes) {
        let comparison = files.get(&change.path).map(|basis| &basis.comparison);
        let symbols = change.symbols.iter().flatten();
        for sym in symbols.filter(|s| is_callable(s) || is_class(s)) {
            let known = comparison.and_then(|c| c.symbol_changes.get(&symbol_id(sym)));
            // Without a comparison it may be new here.
            if change.status == "Added" || matches!(known, None | Some(SymbolChange::Added)) {
                let key = counterpart_key(sym).0;
                let test = sym.is_test_function() || is_test_twin(sym);
                gained.insert((language(&change.path), key, test));
            }
        }
    }
    for change in primary_changes(&packet.changes) {
        let Some(basis) = files.get_mut(&change.path) else {
            continue;
        };
        let family = language(&change.path);
        // A `#[test]` is not where a function went, nor is a helper beside another
        // function of the name, unless it comes from the tests itself. Any other
        // helper can be: a file can be a test module as a whole, and its items do
        // not tell.
        let old_path = change.old_path.as_ref().unwrap_or(&change.path);
        let of_tests = is_test_path(&old_path.to_string_lossy());
        let moved = |sym: &Symbol| {
            let (key, test) = counterpart_key(sym);
            let test = test || of_tests;
            gained.contains(&(family, key.clone(), false))
                || (test && gained.contains(&(family, key, true)))
        };
        let (there, gone): (Vec<Symbol>, Vec<Symbol>) =
            std::mem::take(&mut basis.comparison.removed_callables)
                .into_iter()
                .partition(moved);
        basis.comparison.moved_callables = there;
        basis.comparison.removed_callables = gone;
        let (there, gone): (Vec<Symbol>, Vec<Symbol>) =
            std::mem::take(&mut basis.comparison.removed_classes)
                .into_iter()
                .partition(moved);
        basis.comparison.moved_classes = there;
        basis.comparison.removed_classes = gone;
        if change.status == "Deleted" {
            basis.comparison.missing.retain(|sym| !moved(sym));
        }
    }
}

fn language(path: &Path) -> Option<Family> {
    file_family(&path.to_string_lossy())
}

fn is_callable(sym: &Symbol) -> bool {
    matches!(sym.kind, SymbolKind::Function | SymbolKind::Method)
}

fn is_class(sym: &Symbol) -> bool {
    sym.kind == SymbolKind::Class
}

/// Whether `sym` is a function `name` that stands in no class or function.
fn is_function_at_top(sym: &Symbol, name: &str) -> bool {
    is_callable(sym) && sym.name == name && sym.qualified_name.as_deref().is_none_or(|q| q == name)
}

/// Whether the file on disk is the one of `commit`, or is missing in both.
/// Line endings are not compared: a checkout may write CRLF.
pub(super) fn disk_holds(
    repo: &gix::Repository,
    commit: &str,
    project_root: &Path,
    path: &Path,
) -> bool {
    let committed = read_blob_at(repo, Some(commit), path);
    match (committed, std::fs::read(project_root.join(path))) {
        (Some(committed), Ok(disk)) => committed
            .iter()
            .filter(|&&byte| byte != b'\r')
            .eq(disk.iter().filter(|&&byte| byte != b'\r')),
        (None, Err(err)) => err.kind() == std::io::ErrorKind::NotFound,
        _ => false,
    }
}

/// The current file gave no symbols: what it had may or may not still be there.
fn nothing_to_compare(previous: &[Symbol]) -> SymbolComparison {
    SymbolComparison {
        missing: previous.iter().filter(|s| is_surface(s)).cloned().collect(),
        ..SymbolComparison::default()
    }
}

/// Symbols that get a reason of their own, also when they are removed.
fn is_surface(sym: &Symbol) -> bool {
    sym.is_public || sym.entrypoint_kind.is_some()
}

fn compare_with_worktree(
    project_root: &Path,
    change: &ChangedFile,
    old_path: &Path,
    previous_text: &str,
    previous: &[Symbol],
    current: &[Symbol],
) -> SymbolComparison {
    // Same read as `analyze_file`, so the byte offsets fit.
    let Ok(current_text) = read_to_string_with_encoding(&project_root.join(&change.path)) else {
        return nothing_to_compare(previous);
    };
    let (Some(before), Some(after)) = (
        languages::syntax_facts(old_path, previous_text),
        languages::syntax_facts(&change.path, &current_text),
    ) else {
        return nothing_to_compare(previous);
    };

    let python = change.path.extension().is_some_and(|e| e == "py");
    let old = Version::new(previous_text, previous, &before, python);
    let new = Version::new(&current_text, current, &after, python);
    let renamed = old_path != change.path.as_path();
    let mut result = compare_symbols(&old, &new, renamed);
    result.outside_changed = old.outside() != new.outside();

    // A broken current file cuts symbols short or hides them.
    if after.has_errors {
        result
            .symbol_changes
            .retain(|_, c| *c == SymbolChange::Unchanged);
        result.only_members_changed.clear();
    }
    // A symbol can be missing from a previous version only because the grammar
    // could not read it, so neither "added" nor "removed" is proven then.
    if before.has_errors {
        result
            .symbol_changes
            .retain(|_, c| *c != SymbolChange::Added);
        result.only_members_changed.clear();
    }
    result.removal_proven = !after.has_errors && !before.has_errors;
    result.production_unchanged = result.removal_proven && old.production() == new.production();
    if !result.removal_proven {
        result.removed_callables.clear();
        result.removed_classes.clear();
    }
    result
}

/// One side of the comparison.
struct Version<'a> {
    /// The source with every comment byte set to NUL, so that offsets still fit.
    code: String,
    symbols: &'a [Symbol],
    /// The bytes each symbol is compared by. What no span holds is compared by
    /// [`Version::outside`], so no code is left out of both.
    spans: Vec<Option<Range<usize>>>,
    strings: &'a [Range<usize>],
    tests: &'a [Range<usize>],
    reexports: &'a [Reexport],
    /// The names of `reexports` by their bytes, each as a declaration of its own.
    alone: BTreeMap<(i32, i32), &'a str>,
    python: bool,
}

impl<'a> Version<'a> {
    fn new(
        original: &str,
        symbols: &'a [Symbol],
        facts: &'a languages::SyntaxFacts,
        python: bool,
    ) -> Self {
        let code = blank_out(original, &facts.comments);
        let names = facts.reexports.iter().flat_map(|r| &r.names);
        let alone = names
            .filter_map(|name| {
                let start = i32::try_from(name.range.start).ok()?;
                let end = i32::try_from(name.range.end).ok()?;
                Some(((start, end), name.alone.as_str()))
            })
            .collect();
        // The symbol itself and what the syntax tree puts in front of it.
        let spans = symbols
            .iter()
            .map(|sym| {
                let start = usize::try_from(sym.byte_start?).ok()?;
                let end = usize::try_from(sym.byte_end?).ok()?;
                code.get(start..end)?;
                let front = facts.fronts.get(&(start, end)).copied().unwrap_or(start);
                Some(front..end)
            })
            .collect();
        Self {
            code,
            symbols,
            spans,
            strings: &facts.strings,
            tests: &facts.tests,
            reexports: &facts.reexports,
            alone,
            python,
        }
    }

    /// What is around each symbol, by its index.
    fn around(&self) -> Vec<Around<'_>> {
        let range = |i: usize| Some((self.symbols[i].byte_start?, self.symbols[i].byte_end?));
        let mut order: Vec<(i32, i32, usize)> = (0..self.symbols.len())
            .filter_map(|i| range(i).map(|(start, end)| (start, -end, i)))
            .collect();
        order.sort_unstable();
        let mut found = vec![Around::default(); self.symbols.len()];
        let mut heads: BTreeMap<usize, String> = BTreeMap::new();
        // The items that are open at the current one, each with its end.
        let mut open: Vec<(i32, usize)> = Vec::new();
        for (_, end, i) in order {
            open.retain(|(outer, _)| *outer >= -end);
            let mut around = Around::default();
            if let Some((_, outer)) = open.last() {
                around = found[*outer].clone();
                let sym = &self.symbols[*outer];
                if sym.kind == SymbolKind::Module {
                    around.modules.push(&sym.name);
                }
                let head = heads.entry(*outer).or_insert_with(|| self.head(*outer));
                around.heads.push(head.clone());
            }
            found[i] = around;
            open.push((-end, i));
        }
        found
    }

    fn head(&self, index: usize) -> String {
        let text = self.fingerprint(index).map_or(String::new(), |f| f.text);
        let (attributes, item) = attributes_and_item(&text);
        let item = item
            .split(['{', '\n'])
            .next()
            .unwrap_or_default()
            .trim_end();
        attributes.join("\n") + "\n" + item
    }

    fn fingerprint(&self, index: usize) -> Option<Fingerprint> {
        let span = self.spans.get(index)?.clone()?;
        let sym = self.symbols.get(index)?;
        // A name of a `pub use` is compared by the declaration that it would have
        // alone, which says all of it, not with its neighbours in the list.
        if let (Some(start), Some(end)) = (sym.byte_start, sym.byte_end)
            && let Some(alone) = self.alone.get(&(start, end))
        {
            return Some(Fingerprint {
                text: (*alone).to_string(),
                is_public: sym.is_public,
                metadata: Vec::new(),
            });
        }
        let text = self
            .code_lines(span)
            .into_iter()
            .map(|(_, line)| line)
            .collect::<Vec<_>>()
            .join("\n")
            .trim_start()
            .to_string();
        Some(Fingerprint {
            text,
            is_public: sym.is_public,
            metadata: sym
                .metadata
                .iter()
                .filter(|(k, _)| !SHARED_FACTS.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.replace('\r', "")))
                .collect(),
        })
    }

    /// The sorted lines that no symbol span holds, so that moved code compares
    /// as equal.
    fn outside(&self) -> Vec<String> {
        let declarations = self.reexports.iter().map(|r| &r.whole);
        let spans = self.spans.iter().flatten().chain(declarations).collect();
        let mut lines = self.lines_around(spans, false);
        lines.sort_unstable();
        lines
    }

    /// The lines of the file, in order and as written, without the items and
    /// statements that have a `#[cfg(test)]`.
    fn production(&self) -> Vec<String> {
        self.lines_around(self.tests.iter().collect(), true)
    }

    /// The lines of the class at `index`, in order, without the functions inside
    /// that are symbols (0899). `None` for what is no class. What only says that
    /// a class is empty goes with the first method and is no own part: `pass`,
    /// `...` or a `{}`, in a line of its own or not.
    fn own_part(&self, index: usize) -> Option<Vec<String>> {
        if self.symbols.get(index)?.kind != SymbolKind::Class {
            return None;
        }
        let whole = self.spans.get(index)?.clone()?;
        let inside = self
            .symbols
            .iter()
            .zip(&self.spans)
            .filter(|(sym, _)| is_callable(sym))
            .filter_map(|(_, span)| span.as_ref())
            .filter(|span| whole.start < span.start && span.end <= whole.end)
            .collect();
        let mut lines = self.lines_between(whole, inside, false);
        if self.python {
            for line in &mut lines {
                let bare = line.trim_end_matches([';', ' ', '\t']);
                let head = bare
                    .strip_suffix("pass")
                    .or_else(|| bare.strip_suffix("..."))
                    .map(str::trim_end)
                    .filter(|head| head.is_empty() || head.ends_with(':'));
                if let Some(head) = head {
                    *line = head.to_string();
                }
            }
            lines.retain(|line| !line.is_empty());
        } else if let Some(last) = lines.pop() {
            // The brace that ends the class is a line of its own, however it is
            // written.
            match last.strip_suffix('}').map(str::trim_end) {
                Some(head) if !head.is_empty() => {
                    lines.extend([head.to_string(), "}".to_string()]);
                }
                _ => lines.push(last),
            }
        }
        Some(lines)
    }

    /// The lines that none of `spans` holds. With `exact`, indentation counts, and
    /// so does a line of only `;` or `,`, which can be what a symbol left behind.
    fn lines_around(&self, spans: Vec<&Range<usize>>, exact: bool) -> Vec<String> {
        self.lines_between(0..self.code.len(), spans, exact)
    }

    /// [`Self::lines_around`] of a part of the file that holds all `spans`.
    fn lines_between(
        &self,
        whole: Range<usize>,
        mut spans: Vec<&Range<usize>>,
        exact: bool,
    ) -> Vec<String> {
        spans.sort_by_key(|span| span.start);

        let mut gaps = Vec::new();
        let mut at = whole.start;
        for span in spans {
            if span.start > at {
                gaps.push(at..span.start);
            }
            at = at.max(span.end);
        }
        gaps.push(at..whole.end);

        gaps.into_iter()
            .flat_map(|gap| self.code_lines(gap))
            .filter_map(|(in_string, line)| {
                if in_string {
                    return Some(line);
                }
                // Indentation is code in Python.
                let line = if exact || self.python {
                    line
                } else {
                    line.trim_start().to_string()
                };
                let code = !line
                    .chars()
                    .all(|c| c.is_whitespace() || (!exact && (c == ';' || c == ',')));
                code.then_some(line)
            })
            .collect()
    }

    /// The lines of `range` that count, each with whether it starts inside a
    /// string. Comments are gone, and blank lines and trailing blanks count only
    /// inside a string.
    fn code_lines(&self, range: Range<usize>) -> Vec<(bool, String)> {
        let mut at = range.start;
        let mut lines = Vec::new();
        for piece in self.code.get(range).unwrap_or("").split_inclusive('\n') {
            let start = at;
            at += piece.len();
            let starts_inside = self.in_string(start);
            let ends_inside = piece.ends_with('\n') && self.in_string(at - 1);
            // Also drops the CR of a CRLF work tree.
            let mut line = without_comments(piece.trim_end_matches(['\r', '\n']));
            if !ends_inside {
                line.truncate(line.trim_end().len());
            }
            if starts_inside || !line.is_empty() {
                lines.push((starts_inside, line));
            }
        }
        lines
    }

    fn in_string(&self, at: usize) -> bool {
        let after = self.strings.partition_point(|s| s.start < at);
        after
            .checked_sub(1)
            .and_then(|i| self.strings.get(i))
            .is_some_and(|s| at < s.end)
    }
}

pub(super) fn blank_out(content: &str, comments: &[Range<usize>]) -> String {
    let mut bytes = content.as_bytes().to_vec();
    for range in comments {
        if let Some(part) = bytes.get_mut(range.clone()) {
            let last = part.len().saturating_sub(1);
            for (index, byte) in part.iter_mut().enumerate() {
                // Some comment nodes end with the line break.
                if index != last || *byte != b'\n' {
                    *byte = 0;
                }
            }
        }
    }
    // Whole characters were replaced, so this stays valid UTF-8.
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Remove the NULs that stand for comments, with the blanks around them: one
/// space stays between code, nothing at the end of a line.
fn without_comments(line: &str) -> String {
    if !line.contains('\0') {
        return line.to_string();
    }
    let blank = |c: char| matches!(c, ' ' | '\t' | '\0');
    let mut out = String::new();
    let mut rest = line;
    while !rest.is_empty() {
        let (text, tail) = rest.split_at(rest.find(blank).unwrap_or(rest.len()));
        out.push_str(text);
        let (run, next) = tail.split_at(tail.find(|c| !blank(c)).unwrap_or(tail.len()));
        match run.split_once('\0') {
            None => out.push_str(run),
            Some(_) if next.is_empty() => {}
            Some((indent, _)) if out.is_empty() => out.push_str(indent),
            Some(_) => out.push(' '),
        }
        rest = next;
    }
    out
}

/// Facts that follow from the text of an item and of all others of its name, so
/// that they change when one of the others does, and its place in the file. What
/// a decorator does also follows from the imports (0909).
const SHARED_FACTS: [&str; 5] = [
    KEPT_BY_DECORATOR,
    META_CALL_SCOPE,
    META_CALL_PARAMS,
    META_CALL_MODULE,
    META_MOD_FILE,
];

#[derive(PartialEq, Eq)]
struct Fingerprint {
    text: String,
    is_public: bool,
    metadata: Vec<(String, String)>,
}

/// The items around a symbol, from the outermost: its inline modules, and the
/// first line of each item with the attributes above it.
#[derive(Clone, Default)]
struct Around<'a> {
    modules: Vec<&'a str>,
    heads: Vec<String>,
}

/// A symbol with what decides its counterpart in the other version.
struct Candidate<'a> {
    print: Option<Fingerprint>,
    /// Of a class, see [`Version::own_part`].
    own: Option<Vec<String>>,
    sym: &'a Symbol,
    around: Around<'a>,
}

impl Candidate<'_> {
    /// All `cfg` that are written above it.
    fn conditions(&self) -> Vec<&str> {
        let text = self.print.as_ref().map_or("", |print| print.text.as_str());
        let mut attributes = attributes_and_item(text).0;
        attributes.retain(|a| a.starts_with("#[cfg("));
        attributes
    }

    /// The attributes and the item without its visibility.
    fn bare_text(&self) -> Option<(Vec<&str>, &str)> {
        let (attributes, item) = attributes_and_item(&self.print.as_ref()?.text);
        Some((attributes, without_visibility(item)))
    }
}

/// The Rust attributes that `text` starts with, and the rest of it.
fn attributes_and_item(text: &str) -> (Vec<&str>, &str) {
    let mut attributes = Vec::new();
    let mut rest = text.trim_start();
    while rest.starts_with("#[") {
        let (mut depth, mut quoted, mut escaped) = (0usize, false, false);
        let end = rest.char_indices().find_map(|(at, c)| {
            match c {
                _ if escaped => escaped = false,
                '\\' if quoted => escaped = true,
                '"' => quoted = !quoted,
                '[' if !quoted => depth += 1,
                ']' if !quoted => depth -= 1,
                _ => {}
            }
            (depth == 0 && c == ']').then_some(at + 1)
        });
        let Some(end) = end else { break };
        attributes.push(&rest[..end]);
        rest = rest[end..].trim_start();
    }
    (attributes, rest)
}

/// `item` without the `pub` or `pub(..)` that it starts with.
fn without_visibility(item: &str) -> &str {
    let Some(rest) = item.strip_prefix("pub") else {
        return item;
    };
    if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
        return item;
    }
    let rest = rest.trim_start();
    match rest.strip_prefix('(').and_then(|r| r.split_once(')')) {
        Some((_, rest)) => rest.trim_start(),
        None => rest,
    }
}

/// How near two items of one name are to each other.
#[derive(Clone, Copy)]
enum Place {
    /// Inside the same items, such as modules and `impl` blocks, and with the same
    /// `cfg` conditions on all of them.
    Same,
    Module,
    File,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fit {
    Equal,
    /// Only the visibility differs.
    SameText,
    SameVisibility,
    /// An exported one goes first, then an internal one, so that lost access is
    /// not missed.
    Any,
}

/// One name can stand for several items, such as of two inline modules or `cfg`
/// twins. An item keeps its counterpart in its own place; only what finds none
/// there can have come from elsewhere in the file.
const PLACES: [Place; 3] = [Place::Same, Place::Module, Place::File];
const FITS: [Fit; 4] = [Fit::Equal, Fit::SameText, Fit::SameVisibility, Fit::Any];

/// The index in `old` of the counterpart of `new`, and whether another one is as
/// near. Then not even an equal text is proof, as the other one can have got it.
///
/// With `crossing`, one of the two exists only in tests, as when a helper got a
/// `#[cfg(test)]` or was moved into the test module. What others could use is
/// gone if it is only in another module now, and a `#[test]` there is just a test
/// of its name.
fn counterpart(
    old: &[Candidate],
    new: &Candidate,
    crossing: bool,
    place: Place,
    fit: Fit,
) -> Option<(usize, bool)> {
    let near = |o: &&Candidate| {
        (o.sym.is_in_tests() != new.sym.is_in_tests()) == crossing
            && match place {
                Place::Same => {
                    o.around.heads == new.around.heads && o.conditions() == new.conditions()
                }
                Place::Module => o.around.modules == new.around.modules,
                Place::File => {
                    !crossing
                        || !(is_surface(o.sym) || is_surface(new.sym))
                            && o.sym.is_test_function() == new.sym.is_test_function()
                }
            }
    };
    let find = |fits: &dyn Fn(&Candidate) -> bool| old.iter().position(|o| near(&o) && fits(o));
    let at = match fit {
        Fit::Equal => find(&|o| new.print.is_some() && o.print == new.print),
        Fit::SameText => {
            let text = new.bare_text()?;
            find(&|o| o.bare_text().as_ref() == Some(&text))
        }
        Fit::SameVisibility => find(&|o| {
            (o.sym.is_public, o.sym.is_exported()) == (new.sym.is_public, new.sym.is_exported())
        }),
        Fit::Any => find(&|o| o.sym.is_exported())
            .or_else(|| find(&|o| o.sym.is_public))
            .or_else(|| find(&|_| true)),
    }?;
    Some((at, old.iter().filter(near).count() > 1))
}

/// Match by key, then by `PLACES` and `FITS`. A current symbol equal to its previous one
/// is unchanged; previous ones without a counterpart are missing. A change entry
/// is left out when the texts cannot be compared.
fn compare_symbols(old: &Version, new: &Version, renamed: bool) -> SymbolComparison {
    let mut around_old = old.around();
    let mut around_new = new.around();
    let mut unused: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
    for (index, sym) in old.symbols.iter().enumerate() {
        unused
            .entry(counterpart_key(sym).0)
            .or_default()
            .push(Candidate {
                print: old.fingerprint(index),
                own: old.own_part(index),
                sym,
                around: std::mem::take(&mut around_old[index]),
            });
    }
    let not_comparable: HashSet<String> = unused
        .iter()
        .filter(|(_, candidates)| candidates.iter().any(|c| c.print.is_none()))
        .map(|(key, _)| key.clone())
        .collect();

    let known: HashSet<(String, bool)> = old.symbols.iter().map(counterpart_key).collect();

    let mut result = SymbolComparison::default();
    let mut added = Vec::new();
    let mut open = Vec::new();
    for (index, sym) in new.symbols.iter().enumerate() {
        let key = counterpart_key(sym).0;
        if unused.contains_key(&key) {
            let mine = Candidate {
                print: new.fingerprint(index),
                own: new.own_part(index),
                sym,
                around: std::mem::take(&mut around_new[index]),
            };
            open.push((key, mine));
        } else {
            added.push((sym, new.fingerprint(index)));
        }
    }

    let mut edited = Vec::new();
    // Exported ones whose counterpart could be that of another item too.
    let mut doubtful: BTreeMap<(String, bool), Vec<&Symbol>> = BTreeMap::new();
    let passes = [false, true].into_iter().flat_map(|crossing| {
        PLACES
            .iter()
            .flat_map(move |p| FITS.iter().map(move |f| (crossing, *p, *f)))
    });
    for (crossing, place, fit) in passes {
        let mut without = Vec::new();
        for (key, mine) in open {
            let found = unused.get_mut(&key).and_then(|candidates| {
                counterpart(candidates, &mine, crossing, place, fit)
                    .map(|(at, doubt)| (candidates.swap_remove(at), doubt))
            });
            let Some((Candidate { sym: old, own, .. }, doubt)) = found else {
                without.push((key, mine));
                continue;
            };
            if doubt && old.is_exported() {
                doubtful.entry(counterpart_key(old)).or_default().push(old);
            }
            let id = symbol_id(mine.sym);
            if fit == Fit::Equal {
                result.symbol_changes.insert(id, SymbolChange::Unchanged);
                continue;
            }
            // In doubt about the counterpart nothing is proven.
            if !doubt && own.is_some() && own == mine.own {
                result.only_members_changed.insert(id.clone());
            }
            if old.is_exported() && !mine.sym.is_exported() {
                result.narrowed.insert(id);
            } else if old.is_public && !mine.sym.is_public {
                result.narrowed_internal.insert(id);
            }
            edited.push((key, mine));
        }
        open = without;
    }
    // What is still open is one more item of a known name, or the first one that is
    // not a test, or is one.
    let (more, first): (Vec<_>, Vec<_>) = open
        .into_iter()
        .partition(|(key, mine)| known.contains(&(key.clone(), mine.sym.is_in_tests())));
    added.extend(first.into_iter().map(|(_, mine)| (mine.sym, mine.print)));
    for (key, mine) in edited.into_iter().chain(more) {
        if !is_surface(mine.sym) {
            result.private_changed = true;
        }
        if mine.print.is_some() && !not_comparable.contains(&key) {
            result
                .symbol_changes
                .insert(symbol_id(mine.sym), SymbolChange::Modified);
        }
    }

    for (sym, mine) in added {
        // A renamed file changes the key of names built from the path, such as
        // an anonymous default export.
        let same = renamed
            && mine.is_some()
            && unused.values_mut().any(|candidates| {
                let at = candidates.iter().position(|old| {
                    old.sym.kind == sym.kind && old.sym.name == sym.name && old.print == mine
                });
                at.map(|at| candidates.swap_remove(at)).is_some()
            });
        let change = if same {
            SymbolChange::Unchanged
        } else {
            if !is_surface(sym) {
                result.private_changed = true;
            }
            SymbolChange::Added
        };
        result.symbol_changes.insert(symbol_id(sym), change);
    }

    // What is left over has no counterpart.
    result.private_changed |= unused.values().flatten().any(|old| !is_surface(old.sym));
    result.missing = old
        .symbols
        .iter()
        .filter(|sym| {
            is_surface(sym)
                && unused
                    .get(&counterpart_key(sym).0)
                    .is_some_and(|left| left.iter().any(|old| std::ptr::eq(old.sym, *sym)))
        })
        .map(|sym| {
            // In doubt it is the exported one that is gone, so that no lost
            // public item is told as an internal one.
            let exported = doubtful
                .get_mut(&counterpart_key(sym))
                .filter(|_| !sym.is_exported())
                .and_then(Vec::pop);
            exported.unwrap_or(sym).clone()
        })
        .collect();
    let current: HashSet<(String, bool)> = new.symbols.iter().map(counterpart_key).collect();
    let left_over = |sym: &&Symbol| {
        let key = counterpart_key(sym);
        !current.contains(&key)
            && unused
                .get(&key.0)
                .is_some_and(|left| left.iter().any(|old| std::ptr::eq(old.sym, *sym)))
    };
    result.removed_callables = old
        .symbols
        .iter()
        .filter(|sym| is_callable(sym))
        .filter(left_over)
        .cloned()
        .collect();
    // A function of the name in its place can still be called as the class was.
    result.removed_classes = old
        .symbols
        .iter()
        .filter(|sym| is_class(sym))
        .filter(left_over)
        .filter(|sym| {
            !new.symbols
                .iter()
                .any(|now| is_function_at_top(now, &sym.name))
        })
        .cloned()
        .collect();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::model::Config;
    use crate::impact::analysis::ImpactProvider;
    use crate::impact::analysis::semantic::SemanticImpactProvider;
    use crate::impact::enrichment::signature_delta::SignatureDeltaProvider;
    use crate::impact::enrichment::{EnrichmentContext, EnrichmentProvider};
    use crate::impact::packet::{RiskImpact, RiskLevel};
    use crate::policy::rules::Rules;
    use crate::state::storage::StorageManager;
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use tempfile::{TempDir, tempdir};

    const BASE: &str = "pub fn alpha() -> u32 {\n    1\n}\n\npub fn beta() -> u32 {\n    2\n}\n\npub fn gamma() -> u32 {\n    3\n}\n\nfn helper() -> u32 {\n    4\n}\n";

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git command");
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn repo_with(content: &str) -> TempDir {
        let dir = tempdir().unwrap();
        git(dir.path(), &["init", "-b", "main"]);
        git(dir.path(), &["config", "core.autocrlf", "false"]);
        fs::write(dir.path().join("lib.rs"), content).unwrap();
        git(dir.path(), &["add", "lib.rs"]);
        git(dir.path(), &["commit", "-m", "base", "--no-gpg-sign"]);
        dir
    }

    fn packet_for(dir: &Path, path: &str, status: &str, old_path: Option<&str>) -> ImpactPacket {
        let content = fs::read_to_string(dir.join(path)).unwrap();
        // As the change run reads the file.
        let symbols = languages::parse_symbols(Path::new(path), &content)
            .unwrap()
            .map(|s| {
                let mut s = languages::split_reexports(Path::new(path), &content, s);
                mark_own_entrypoints(Path::new(path), &content, &mut s);
                s
            });
        ImpactPacket {
            changes: vec![ChangedFile {
                path: PathBuf::from(path),
                status: status.to_string(),
                old_path: old_path.map(PathBuf::from),
                symbols,
                ..ChangedFile::default()
            }],
            ..ImpactPacket::default()
        }
    }

    fn score(packet: &ImpactPacket) -> RiskImpact {
        SemanticImpactProvider
            .analyze(packet, &Rules::default(), &Config::default())
            .unwrap()
    }

    fn loaded(dir: &Path, path: &str, status: &str, old_path: Option<&str>) -> ImpactPacket {
        let mut packet = packet_for(dir, path, status, old_path);
        load(dir, &mut packet);
        packet
    }

    #[test]
    fn a_file_without_public_symbols_does_not_count_more_than_before() {
        let base = "use std::fmt;\n\nfn checks() {\n    1;\n}\n";
        let edited = base.replace("fmt", "io").replace("1;", "2;");

        let dir = repo_with(base);
        fs::write(dir.path().join("lib.rs"), base.replace("1;", "2;")).unwrap();
        let private = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(private.texts(), Vec::<String>::new());
        fs::write(dir.path().join("lib.rs"), &edited).unwrap();
        let outside = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(
            outside.texts(),
            vec!["Code outside known symbols changed: lib.rs"]
        );

        // The same edit in a test file.
        fs::create_dir(dir.path().join("tests")).unwrap();
        fs::write(dir.path().join("tests").join("t.rs"), &edited).unwrap();
        let test_file = score(&loaded(dir.path(), "tests/t.rs", "Renamed", Some("lib.rs")));
        assert_eq!(test_file.texts(), Vec::<String>::new());
    }

    #[test]
    fn an_edit_of_inline_tests_is_no_risk() {
        let tests = "\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    pub struct Case(u32);\n\n    #[test]\n    fn adds() {\n        assert_eq!(alpha(), 1);\n    }\n}\n";
        let base = format!("{BASE}{tests}");
        let reasons = |content: &str| {
            let dir = repo_with(&base);
            fs::write(dir.path().join("lib.rs"), content).unwrap();
            let mut packet = loaded(dir.path(), "lib.rs", "Modified", None);
            let storage =
                StorageManager::init_from_conn(rusqlite::Connection::open_in_memory().unwrap());
            let config = Config::default();
            let context = EnrichmentContext {
                storage: &storage,
                config: &config,
                file_id_map: HashMap::new(),
                project_root: dir.path().to_path_buf(),
                warnings: Default::default(),
                deadline: std::time::Instant::now() + std::time::Duration::from_secs(120),
                skip_git_history_enrichment: false,
                history_budget: None,
                overall_deadline: None,
            };
            SignatureDeltaProvider
                .enrich(&context, &mut packet)
                .unwrap();
            score(&packet).texts()
        };

        let body = base.replace("alpha(), 1", "alpha() + 0, 1");
        assert_eq!(reasons(&body), Vec::<String>::new());
        let public_item = base.replace("Case(u32)", "Case(u64)");
        assert_eq!(reasons(&public_item), Vec::<String>::new());
        let signature = base.replace("fn adds()", "fn adds(n: u32)");
        assert_eq!(reasons(&signature), Vec::<String>::new());
        let import = base.replace("use super::*;", "use super::{alpha, beta};");
        assert_eq!(reasons(&import), Vec::<String>::new());
        assert_eq!(reasons(BASE), Vec::<String>::new());
        let comment = body.replace("pub fn beta", "/// Two.\npub fn beta");
        assert_eq!(reasons(&comment), Vec::<String>::new());

        // Production code beside it counts as before.
        assert_eq!(
            reasons(&body.replace("    2\n", "    20\n")),
            vec!["Public symbol modified: beta"]
        );
        assert_eq!(
            reasons(&body.replace("    4\n", "    40\n")),
            vec!["Private code changed: lib.rs"]
        );
        // A function that only tests can see from now on is gone for the others.
        assert_eq!(
            reasons(&base.replace("pub fn beta", "#[cfg(test)]\npub fn beta")),
            vec!["Public symbol modified: beta"]
        );
        // `any` also builds without tests, and broken code proves nothing.
        let any = base.replace("cfg(test)", "cfg(any(test, unix))");
        assert!(!reasons(&any).is_empty());
        assert!(!reasons(&body.replace("4\n}", "4\n")).is_empty());
    }

    #[test]
    fn test_only_imports_constants_and_statements_are_no_risk() {
        let base = format!(
            "#[cfg(test)]\nuse std::path::Path;\n{BASE}\n#[cfg(test)]\nstatic SEEN: u32 = 1;\n\npub fn delta() {{\n    #[cfg(test)]\n    alpha();\n    beta();\n}}\n"
        );
        let reasons = |content: &str| {
            let dir = repo_with(&base);
            fs::write(dir.path().join("lib.rs"), content).unwrap();
            score(&loaded(dir.path(), "lib.rs", "Modified", None)).texts()
        };
        for (from, to) in [
            ("path::Path;", "path::PathBuf;"),
            ("#[cfg(test)]\nuse std::path::Path;\n", ""),
            ("SEEN: u32 = 1", "SEEN: u32 = 2"),
            ("    #[cfg(test)]\n    alpha();\n", ""),
        ] {
            let edited = base.replace(from, to);
            assert_ne!(edited, base);
            assert_eq!(reasons(&edited), Vec::<String>::new(), "{from}");
        }

        // The attribute itself decides what is production code.
        assert_eq!(
            reasons(&base.replace("    #[cfg(test)]\n    alpha", "    alpha")),
            vec!["Public symbol modified: delta"]
        );
        assert_eq!(
            reasons(&base.replace("#[cfg(test)]\nstatic", "static")),
            vec!["Code outside known symbols changed: lib.rs"]
        );
        assert_eq!(
            reasons(&base.replace(
                "cfg(test)]\nstatic SEEN: u32 = 1",
                "cfg(unix)]\nstatic SEEN: u32 = 1"
            )),
            vec!["Code outside known symbols changed: lib.rs"]
        );
    }

    #[test]
    fn production_code_beside_a_test_attribute_counts() {
        let base = "pub fn delta(prod: &mut u32) {\n    #[cfg(test)]\n    thread_local! { static A: u32 = 1; }\n    *prod = 1;\n    #[cfg(test)]\n    {\n        seen();\n    }\n}\n\npub trait Epsilon {\n    fn f(#[cfg(test)] _: u8, prod: u8);\n}\n\npub struct Zeta {\n    #[cfg(test)]\n    pub seen: u32,\n    pub prod: u32,\n}\n";
        let reasons = |from: &str, to: &str| {
            let dir = repo_with(base);
            let edited = base.replace(from, to);
            assert_ne!(edited, base);
            fs::write(dir.path().join("lib.rs"), edited).unwrap();
            score(&loaded(dir.path(), "lib.rs", "Modified", None)).texts()
        };
        for (from, to) in [
            ("*prod = 1", "*prod = 2"),
            ("prod: u8", "prod: u16"),
            ("pub prod: u32", "pub prod: u64"),
        ] {
            assert_ne!(reasons(from, to), Vec::<String>::new(), "{from}");
        }
        assert_eq!(reasons("seen();", "saw();"), Vec::<String>::new());
    }

    #[test]
    fn a_lone_terminator_is_production_code() {
        let base = "pub fn run() -> i32 {\n    one()\n    ;\n    -2\n}\n";
        let dir = repo_with(base);
        fs::write(dir.path().join("lib.rs"), base.replace("    ;\n", "")).unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.texts(), vec!["Public symbol modified: run"]);
    }

    /// What a decorator does follows from the imports too, so an edit there is
    /// none of the function (0909).
    #[test]
    fn another_import_of_a_decorator_is_no_edit_of_its_function() {
        let base = "from overrides import override\n\n\nclass Kit:\n    @override\n    def run(self):\n        pass\n";
        let dir = repo_with(BASE);
        fs::write(dir.path().join("kit.py"), base).unwrap();
        git(dir.path(), &["add", "kit.py"]);
        git(dir.path(), &["commit", "-m", "kit", "--no-gpg-sign"]);
        let edited = base.replace("from overrides", "from typing");
        fs::write(dir.path().join("kit.py"), edited).unwrap();
        let impact = score(&loaded(dir.path(), "kit.py", "Modified", None));
        assert_eq!(
            impact.texts(),
            vec!["Code outside known symbols changed: kit.py"]
        );
    }

    #[test]
    fn the_order_of_production_lines_counts_beside_test_edits() {
        let base =
            "pub fn run() {\n    one();\n    two();\n}\n\n#[cfg(test)]\nfn case() {\n    1;\n}\n";
        let dir = repo_with(base);
        let edited = base
            .replace("one();\n    two();", "two();\n    one();")
            .replace("1;", "2;");
        fs::write(dir.path().join("lib.rs"), edited).unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.texts(), vec!["Public symbol modified: run"]);
    }

    #[test]
    fn private_edit_leaves_public_symbols_alone() {
        let dir = repo_with(BASE);
        fs::write(dir.path().join("lib.rs"), BASE.replace("    4", "    40")).unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.texts(), vec!["Private code changed: lib.rs"]);
        assert_eq!(impact.level(), Some(RiskLevel::Medium));
    }

    #[test]
    fn moved_and_crlf_functions_are_unchanged() {
        let dir = repo_with(BASE);
        let alpha = "pub fn alpha() -> u32 {\n    1\n}\n\n";
        let moved = format!("{}\n{alpha}", BASE.replace(alpha, ""));
        fs::write(dir.path().join("lib.rs"), moved.replace('\n', "\r\n")).unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert!(impact.texts().is_empty(), "{:?}", impact.texts());
    }

    #[test]
    fn renamed_file_names_only_the_edited_function() {
        let dir = repo_with(BASE);
        fs::remove_file(dir.path().join("lib.rs")).unwrap();
        fs::write(dir.path().join("new.rs"), BASE.replace("    2", "    20")).unwrap();
        let impact = score(&loaded(dir.path(), "new.rs", "Renamed", Some("lib.rs")));
        assert_eq!(impact.texts(), vec!["Public symbol modified: beta"]);
        assert_eq!(impact.level(), Some(RiskLevel::Medium));
    }

    fn removed(packet: &ImpactPacket, path: &str) -> Vec<String> {
        let files = packet.change_basis.files.as_ref().unwrap();
        let callables = &files[Path::new(path)].comparison.removed_callables;
        callables.iter().map(|s| s.name.clone()).collect()
    }

    #[test]
    fn removed_functions_are_private_ones_too_and_deleted_files_count() {
        let dir = repo_with(BASE);
        fs::write(
            dir.path().join("lib.rs"),
            "pub fn alpha() -> u32 {\n    1\n}\n",
        )
        .unwrap();
        let packet = loaded(dir.path(), "lib.rs", "Modified", None);
        assert_eq!(removed(&packet, "lib.rs"), ["beta", "gamma", "helper"]);

        let mut packet = packet_for(dir.path(), "lib.rs", "Deleted", None);
        packet.changes[0].symbols = None;
        fs::remove_file(dir.path().join("lib.rs")).unwrap();
        load(dir.path(), &mut packet);
        assert_eq!(
            removed(&packet, "lib.rs"),
            ["alpha", "beta", "gamma", "helper"]
        );
        assert_eq!(
            score(&packet).texts(),
            [
                "Public symbol removed: alpha",
                "Public symbol removed: beta",
                "Public symbol removed: gamma",
            ]
        );
    }

    #[test]
    fn removed_classes_are_apart_and_a_function_of_the_name_stands_in() {
        let dir = repo_with(BASE);
        let path = dir.path().join("a.py");
        fs::write(&path, "class Gone:\n    pass\n\n\nclass Made:\n    pass\n").unwrap();
        git(dir.path(), &["add", "a.py"]);
        git(dir.path(), &["commit", "-m", "classes", "--no-gpg-sign"]);
        fs::write(&path, "def Made():\n    return 1\n").unwrap();

        let packet = loaded(dir.path(), "a.py", "Modified", None);
        let files = packet.change_basis.files.as_ref().unwrap();
        let comparison = &files[Path::new("a.py")].comparison;
        let names: Vec<&str> = comparison
            .removed_classes
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(names, ["Gone"]);
        assert!(comparison.removed_callables.is_empty());
    }

    /// 0783: test code moves between a file of its own and an inline module, or a
    /// function goes while a test of its name comes in another file.
    #[test]
    fn a_helper_moves_with_the_tests_but_never_into_a_test() {
        let inline = |body: &str| format!("#[cfg(test)]\nmod tests {{\n{body}}}\n");
        let product = "pub(crate) fn setup() {}\n";
        let beside = format!("{product}{}", inline("fn setup() {}\n"));
        let code = "pub(crate) fn setup() {}\n#[test]\nfn t() { setup(); }\n";
        let (inside, named) = (inline(code), inline("#[test]\nfn setup() {}\n"));
        for (before, after, expected) in [
            // From `tests.rs` into the module, and out of it.
            ([BASE, code], [inside.as_str(), ""], &[][..]),
            ([inside.as_str(), BASE], ["", code], &[][..]),
            ([product, BASE], ["", named.as_str()], &["setup"][..]),
            // The other file has a function of the name already.
            ([product, product], ["", beside.as_str()], &["setup"][..]),
            ([product, product], [beside.as_str(), ""], &[][..]),
        ] {
            let dir = tempdir().unwrap();
            let files = ["a.rs", "tests.rs"];
            let write = |texts: [&str; 2]| {
                for (file, text) in files.iter().zip(texts) {
                    fs::write(dir.path().join(file), text).unwrap();
                }
            };
            write(before);
            git(dir.path(), &["init", "-b", "main"]);
            git(dir.path(), &["config", "core.autocrlf", "false"]);
            git(dir.path(), &["add", "."]);
            git(dir.path(), &["commit", "-m", "base", "--no-gpg-sign"]);
            write(after);
            let mut packet = packet_for(dir.path(), "a.rs", "Modified", None);
            let other = packet_for(dir.path(), "tests.rs", "Modified", None);
            packet.changes.extend(other.changes);
            load(dir.path(), &mut packet);
            let mut gone = removed(&packet, "a.rs");
            gone.extend(removed(&packet, "tests.rs"));
            gone.retain(|name| matches!(name.as_str(), "setup" | "t"));
            assert_eq!(gone, expected, "{before:?} -> {after:?}");
        }
    }

    /// 0875: an entry point or handler that is changed, removed or added gets one
    /// line, in place of the one about its access. An ordinary function does not.
    #[test]
    fn an_entry_point_and_a_handler_are_named_as_such() {
        const MARKED: &str = "fn main() {\n    1;\n}\n\n\
            #[actix_web::get(\"/\")]\npub async fn index() -> u32 {\n    1\n}\n\n";
        const PLAIN: &str = "pub fn plain() -> u32 {\n    1\n}\n";
        let full = format!("{MARKED}{PLAIN}");
        for (before, after, expected, level) in [
            (
                full.clone(),
                full.replace('1', "2"),
                [
                    "Entry point changed: main",
                    "Handler changed: index",
                    "Public symbol modified: plain",
                ]
                .as_slice(),
                RiskLevel::Medium,
            ),
            (
                full.clone(),
                PLAIN.to_string(),
                ["Entry point removed: main", "Handler removed: index"].as_slice(),
                RiskLevel::Medium,
            ),
            (
                PLAIN.to_string(),
                full.clone(),
                ["Entry point added: main", "Handler added: index"].as_slice(),
                RiskLevel::Low,
            ),
        ] {
            let dir = repo_with(&before);
            fs::write(dir.path().join("lib.rs"), &after).unwrap();
            let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
            let mut texts = impact.texts();
            texts.sort();
            assert_eq!(texts, expected, "{before:?} -> {after:?}");
            assert_eq!(impact.level(), Some(level), "{after:?}");
        }
    }

    #[test]
    fn new_function_is_added() {
        let dir = repo_with(BASE);
        fs::write(
            dir.path().join("lib.rs"),
            format!("{BASE}\npub fn delta() {{}}\n"),
        )
        .unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.texts(), vec!["Public symbol added: delta"]);
    }

    #[test]
    fn changed_attribute_is_a_change() {
        let base = "#[must_use]\npub fn alpha() -> u32 {\n    1\n}\n";
        let dir = repo_with(base);
        fs::write(
            dir.path().join("lib.rs"),
            base.replace("#[must_use]", "#[inline]"),
        )
        .unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.texts(), vec!["Public symbol modified: alpha"]);
    }

    #[test]
    fn same_name_symbols_compare_as_a_multiset() {
        let base = "#[cfg(unix)]\npub fn run() -> u32 {\n    1\n}\n#[cfg(windows)]\npub fn run() -> u32 {\n    2\n}\n";
        let dir = repo_with(base);
        fs::write(dir.path().join("lib.rs"), base.replace("    2", "    20")).unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.texts(), vec!["Public symbol modified: run"]);
    }

    #[test]
    fn visibility_decides_the_word() {
        for (from, to, reason) in [
            ("pub", "pub(crate)", "Public symbol modified: a"),
            ("pub", "", "Public symbol modified: a"),
            ("pub(crate)", "pub", "Public symbol modified: a"),
            ("", "pub", "Public symbol modified: a"),
            ("pub(crate)", "", "Internal symbol modified: a"),
            ("", "pub(crate)", "Internal symbol modified: a"),
            ("pub(crate)", "pub(super)", "Internal symbol modified: a"),
        ] {
            let dir = repo_with(&format!("{from} fn a() {{}}\n"));
            fs::write(dir.path().join("lib.rs"), format!("{to} fn a() {{}}\n")).unwrap();
            let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
            assert_eq!(impact.texts(), vec![reason], "{from} -> {to}");
            assert_eq!(impact.level(), Some(RiskLevel::Medium), "{from} -> {to}");
        }
    }

    /// The level after `lib.rs` changes from `before` to `after`.
    fn level(before: &str, after: &str) -> RiskLevel {
        let dir = repo_with(before);
        fs::write(dir.path().join("lib.rs"), after).unwrap();
        let mut packet = loaded(dir.path(), "lib.rs", "Modified", None);
        let impact = score(&packet);
        packet.apply_risk_impact(impact);
        packet.finalize_risk_level();
        packet.risk_level
    }

    #[test]
    fn several_edited_symbols_do_not_add_up() {
        let two = |visibility: &str| {
            let before = format!(
                "{visibility} fn a() -> u8 {{\n    1\n}}\n\n{visibility} fn b() -> u8 {{\n    2\n}}\n"
            );
            let after = before.replace("    1", "    10").replace("    2", "    20");
            level(&before, &after)
        };
        assert_eq!(two("pub(crate)"), RiskLevel::Medium);
        assert_eq!(two("pub"), RiskLevel::Medium);

        // The same edit beside a public symbol, private and internal.
        let one = |visibility: &str| {
            let before = format!("pub fn keep() {{}}\n\n{visibility} fn a() -> u8 {{\n    1\n}}\n");
            level(&before, &before.replace("    1", "    10"))
        };
        assert_eq!(one("pub(crate)"), RiskLevel::Medium);
        assert_eq!(one(""), RiskLevel::Medium);
    }

    #[test]
    fn internal_symbols_are_added_and_removed_under_their_own_name() {
        let before = "pub(super) fn gone() {}\n";
        assert_eq!(
            edit("lib.rs", before, "pub(crate) fn fresh() {}\n"),
            vec![
                "Internal symbol removed: gone",
                "Internal symbol added: fresh",
            ]
        );
    }

    /// Two items `run`, in the modules `a` and `b`; an empty text is no item.
    fn two_modules(a: &str, b: &str) -> String {
        format!("mod a {{\n{a}\n}}\nmod b {{\n{b}\n}}\n")
    }

    #[test]
    fn items_of_one_name_are_paired_in_their_place() {
        let krate = |n: u8| format!("    pub(crate) fn run() -> u8 {{\n        {n}\n    }}");
        let open = |n: u8| format!("    pub fn run() -> u8 {{\n        {n}\n    }}");
        let own = |n: u8| format!("    fn run() -> u8 {{\n        {n}\n    }}");
        let before = two_modules(&krate(1), &open(2));
        for (after, mut expected) in [
            // The public one is removed and the internal one edited.
            (
                two_modules(&krate(11), ""),
                vec![
                    "Public symbol removed: run",
                    "Internal symbol modified: run",
                ],
            ),
            // Both bodies are edited.
            (
                two_modules(&krate(11), &open(22)),
                vec![
                    "Internal symbol modified: run",
                    "Public symbol modified: run",
                ],
            ),
            // The public one becomes internal as well.
            (
                two_modules(&krate(11), &krate(22)),
                vec![
                    "Internal symbol modified: run",
                    "Public symbol modified: run",
                ],
            ),
            // The internal one becomes public, the public one is removed.
            (
                two_modules(&open(1), ""),
                vec!["Public symbol modified: run", "Public symbol removed: run"],
            ),
            // The same, but with the text of the removed one.
            (
                two_modules(&open(2), ""),
                vec!["Public symbol modified: run", "Public symbol removed: run"],
            ),
            // They change places.
            (
                two_modules(&open(2), &krate(1)),
                vec!["Public symbol modified: run", "Public symbol modified: run"],
            ),
            // The internal one is removed, the public one is private now.
            (
                two_modules("", &own(3)),
                vec![
                    "Internal symbol removed: run",
                    "Public symbol modified: run",
                ],
            ),
        ] {
            let mut reasons = edit("lib.rs", &before, &after);
            reasons.sort_unstable();
            expected.sort_unstable();
            assert_eq!(reasons, expected, "{after}");
        }
    }

    #[test]
    fn cfg_twins_are_paired_by_their_condition() {
        let gone = ["Public symbol modified: run", "Public symbol removed: run"];
        let sorted = |mut reasons: Vec<String>| {
            reasons.sort_unstable();
            reasons
        };
        let item = |cfg: &str, code: &str| format!("#[cfg({cfg})]\n{code}\n");
        let before = [
            item("unix", "pub fn run() -> u8 { 1 }"),
            item("windows", "pub(crate) fn run() -> u8 { 2 }"),
        ]
        .concat();
        for body in [2, 22] {
            let after = item("windows", &format!("pub fn run() -> u8 {{ {body} }}"));
            assert_eq!(sorted(edit("lib.rs", &before, &after)), gone, "{after}");
        }
        // The twins are modules.
        let twin = |cfg: &str, code: &str| item(cfg, &format!("mod imp {{\n{code}\n}}"));
        let before = [
            twin("unix", "    pub fn run() -> u8 { 1 }"),
            twin("windows", "    pub(crate) fn run() -> u8 { 2 }"),
        ]
        .concat();
        for body in [2, 22] {
            let after = twin("windows", &format!("    pub fn run() -> u8 {{ {body} }}"));
            assert_eq!(sorted(edit("lib.rs", &before, &after)), gone, "{after}");
        }
    }

    #[test]
    fn an_item_of_a_renamed_module_is_known_by_its_text() {
        let before = "mod a {\n    pub(crate) fn run() -> u8 { 1 }\n}\nmod b {\n    pub fn run() -> u8 { 2 }\n}\n";
        let after = "mod z {\n    pub fn run() -> u8 { 1 }\n}\nmod b {\n}\n";
        let reasons = edit("lib.rs", before, after);
        assert!(
            reasons.contains(&"Public symbol removed: run".to_string()),
            "{reasons:?}"
        );
        assert!(
            !reasons.iter().any(|r| r.starts_with("Internal")),
            "{reasons:?}"
        );
    }

    #[test]
    fn a_removed_item_is_internal_only_without_doubt() {
        let sorted = |mut reasons: Vec<String>| {
            reasons.sort_unstable();
            reasons
        };
        let twins = |head: [&str; 2], inner: [&str; 2]| {
            let block = |i: usize| format!("{}\n    {}\n}}\n", head[i], inner[i]);
            [block(0), block(1)]
        };
        let (open, krate) = (
            "pub fn run() -> u8 { 1 }",
            "pub(crate) fn run() -> u8 { 2 }",
        );
        let blocks = twins(
            ["#[cfg(unix)]\nimpl S {", "#[cfg(windows)]\nimpl S {"],
            [open, krate],
        );
        let stacked = [
            format!("#[cfg(feature = \"x\")]\n#[cfg(unix)]\n{open}\n"),
            format!("#[cfg(feature = \"x\")]\n#[cfg(windows)]\n{krate}\n"),
        ];
        let reworded = [
            format!("#[cfg(unix)]\n{open}\n"),
            format!("#[cfg(windows)]\n{krate}\n"),
        ];
        for (before, condition) in [
            (blocks, "windows"),
            (stacked, "windows"),
            (reworded, "not(unix)"),
        ] {
            let after = before[1]
                .replace(
                    "pub(crate) fn run() -> u8 { 2 }",
                    "pub fn run() -> u8 { 22 }",
                )
                .replace("cfg(windows)", &format!("cfg({condition})"));
            let reasons = sorted(edit("lib.rs", &before.concat(), &after));
            assert_eq!(
                reasons.iter().filter(|r| r.contains("removed")).count(),
                1,
                "{reasons:?}"
            );
            assert!(
                reasons
                    .iter()
                    .any(|r| r.starts_with("Public symbol removed: ")),
                "{after}{reasons:?}"
            );
        }
        // The internal twin is known by its condition.
        let before = [
            "#[cfg(a)]\n#[cfg(unix)]\n",
            open,
            "\n#[cfg(a)]\n#[cfg(windows)]\n",
            krate,
            "\n",
        ]
        .concat();
        let after = "#[cfg(a)]\n#[cfg(unix)]\npub fn run() -> u8 { 11 }\n";
        assert_eq!(
            sorted(edit("lib.rs", &before, after)),
            [
                "Internal symbol removed: run",
                "Public symbol modified: run"
            ]
        );
    }

    #[test]
    fn an_untouched_namesake_does_not_take_the_place_of_a_removed_item() {
        let sorted = |mut reasons: Vec<String>| {
            reasons.sort_unstable();
            reasons
        };
        let block = |head: &str, code: &str| format!("{head} {{\n    {code}\n}}\n");
        let open = "pub fn run() -> u8 { 1 }";
        let krate = "pub(crate) fn run() -> u8 { 1 }";
        for [first, second] in [
            ["impl W<u8>", "impl W<u16>"],
            ["#[cfg(unix)]\nimpl W", "#[cfg(windows)]\nimpl W"],
            [
                "#[cfg(a)]\n#[cfg(unix)]\nmod imp",
                "#[cfg(a)]\n#[cfg(windows)]\nmod imp",
            ],
        ] {
            let before = [block(first, open), block(second, krate)].concat();
            // Only the public one is deleted.
            let reasons = sorted(edit("lib.rs", &before, &block(second, krate)));
            assert!(
                reasons.len() == 1 && reasons[0].starts_with("Public symbol removed: "),
                "{first}: {reasons:?}"
            );
            // The other one also becomes public, also with another text, or private.
            for code in [open, "pub fn run() -> u8 { 2 }", "fn run() -> u8 { 2 }"] {
                let reasons = edit("lib.rs", &before, &block(second, code));
                assert!(
                    reasons
                        .iter()
                        .any(|r| r.starts_with("Public symbol removed: "))
                        && !reasons
                            .iter()
                            .any(|r| r.starts_with("Internal symbol removed: ")),
                    "{first}, {code}: {reasons:?}"
                );
            }
        }
    }

    /// An item `run` with its visibility and body.
    type Run = (&'static str, u8);

    /// The visibilities of the removed items `run`, and how many of the others are
    /// unchanged, as the comparison sees it.
    fn removed_and_unchanged(before: &str, after: &str) -> (Vec<&'static str>, usize) {
        let path = Path::new("lib.rs");
        let parse = |text: &str| {
            let symbols = languages::parse_symbols(path, text).unwrap().unwrap();
            (symbols, languages::syntax_facts(path, text).unwrap())
        };
        let (old, new) = (parse(before), parse(after));
        let result = compare_symbols(
            &Version::new(before, &old.0, &old.1, false),
            &Version::new(after, &new.0, &new.1, false),
            false,
        );
        let is_run = |sym: &&Symbol| is_callable(sym);
        let mut removed: Vec<&str> = result
            .missing
            .iter()
            .filter(is_run)
            .map(|s| if s.is_exported() { "pub" } else { "pub(crate)" })
            .collect();
        removed.sort_unstable();
        let unchanged = new.0.iter().filter(is_run).filter(|sym| {
            result.symbol_changes.get(&symbol_id(sym)) == Some(&SymbolChange::Unchanged)
        });
        (removed, unchanged.count())
    }

    /// Whether `Kit` of `file` is an edited class of which only functions differ.
    fn only_functions_differ(file: &str, before: &str, after: &str) -> bool {
        let path = Path::new(file);
        let parse = |text: &str| {
            let symbols = languages::parse_symbols(path, text).unwrap().unwrap();
            (symbols, languages::syntax_facts(path, text).unwrap())
        };
        let (old, new) = (parse(before), parse(after));
        let python = file.ends_with(".py");
        let result = compare_symbols(
            &Version::new(before, &old.0, &old.1, python),
            &Version::new(after, &new.0, &new.1, python),
            false,
        );
        let kit = new.0.iter().find(|s| s.name == "Kit").unwrap();
        assert_eq!(
            result.symbol_changes.get(&symbol_id(kit)),
            Some(&SymbolChange::Modified),
            "{after}"
        );
        result.only_members_changed.contains(&symbol_id(kit))
    }

    #[test]
    fn the_own_part_of_a_class_is_told_from_its_functions() {
        let python = "@dataclass\nclass Kit(Base):\n    size: int = 1\n\n    \
                      @property\n    def half(self):\n        return 1\n\n    \
                      def go(self):\n        return 2\n";
        let script = "export class Kit extends Base {\n  size = 1;\n  get half() {\n    \
                      return 1;\n  }\n  go() {\n    return 2;\n  }\n}\n";
        for (from, to) in [
            ("return 2", "return 3"),
            (
                "    def go",
                "    def more(self):\n        pass\n\n    def go",
            ),
            ("def go(self)", "def went(self)"),
            ("    @property\n", "    @cached_property\n"),
        ] {
            let after = python.replace(from, to);
            assert!(only_functions_differ("a.py", python, &after), "{after}");
        }
        for (from, to) in [
            ("size: int = 1", "size: int = 2"),
            ("size: int = 1", "size: int = 1\n    width: int = 1"),
            ("(Base)", "(Other)"),
            ("@dataclass", "@dataclass(frozen=True)"),
        ] {
            let after = python.replace(from, to);
            assert!(!only_functions_differ("a.py", python, &after), "{after}");
        }
        for (from, to) in [
            ("return 2", "return 3"),
            ("  go()", "  more() {}\n  go()"),
            ("return 2;", "// Why.\n    return 4;"),
        ] {
            let after = script.replace(from, to);
            assert!(only_functions_differ("a.ts", script, &after), "{after}");
        }
        for (from, to) in [
            ("size = 1", "size = 2"),
            ("size = 1;", "size = 1;\n  width = 1;"),
            ("extends Base", "extends Other"),
        ] {
            let after = script.replace(from, to);
            assert!(!only_functions_differ("a.ts", script, &after), "{after}");
        }
        // A class without anything gets its first method, or loses its last.
        for (path, empty, full) in [
            (
                "a.py",
                "class Kit(Base):\n    pass\n",
                "class Kit(Base):\n    def go(self):\n        return 1\n",
            ),
            (
                "a.py",
                "class Kit(Base): pass\n",
                "class Kit(Base):\n    def go(self):\n        return 1\n",
            ),
            (
                "a.py",
                "class Kit(Base): ...  # Why.\n",
                "class Kit(Base):\n    def go(self):\n        return 1\n",
            ),
            (
                "a.py",
                "class Kit(\n    Base,\n): pass;\n",
                "class Kit(\n    Base,\n):\n    def go(self):\n        return 1\n",
            ),
            (
                "a.py",
                "class Kit(Base):\n    \"\"\"Why.\"\"\"\n\n    ...\n",
                "class Kit(Base):\n    \"\"\"Why.\"\"\"\n\n    def go(self):\n        return 1\n",
            ),
            (
                "a.ts",
                "export class Kit extends Base {}\n",
                "export class Kit extends Base {\n  go() {\n    return 1;\n  }\n}\n",
            ),
            (
                "a.ts",
                "export class Kit { size = 1; }\n",
                "export class Kit { size = 1; go() {} }\n",
            ),
        ] {
            assert!(only_functions_differ(path, empty, full), "{empty}");
            assert!(only_functions_differ(path, full, empty), "{empty}");
        }
        for (path, empty, full) in [
            (
                "a.py",
                "class Kit(Base):\n    pass\n",
                "class Kit(Base):\n    size: int\n",
            ),
            (
                "a.ts",
                "export class Kit extends Base {}\n",
                "export class Kit extends Base {\n  size = {};\n}\n",
            ),
        ] {
            assert!(!only_functions_differ(path, empty, full), "{empty}");
            assert!(!only_functions_differ(path, full, empty), "{empty}");
        }
        // The order of fields is that of the arguments of a dataclass.
        let two = "class Kit:\n    a: int\n    b: int\n";
        let turned = "class Kit:\n    b: int\n    a: int\n";
        assert!(!only_functions_differ("a.py", two, turned));
    }

    /// Two items of one name go through every combination of place, visibility,
    /// body, order and removal.
    #[test]
    fn no_removed_public_item_is_told_as_internal() {
        // The heads of the places, and whether they tell the items apart.
        let places = [
            (["mod a {", "mod b {"], true),
            (["impl W<u8> {", "impl W<u16> {"], true),
            (
                ["#[cfg(unix)]\nimpl W {", "#[cfg(windows)]\nimpl W {"],
                true,
            ),
            (
                [
                    "#[cfg(a)]\n#[cfg(unix)]\nmod imp {",
                    "#[cfg(a)]\n#[cfg(windows)]\nmod imp {",
                ],
                true,
            ),
            (["#[cfg(unix)]", "#[cfg(windows)]"], true),
            (["impl W {", "impl W {"], false),
        ];
        let write = |heads: &[&str; 2], items: [Option<Run>; 2], reverse: bool| {
            let mut parts: Vec<String> = Vec::new();
            for (head, item) in heads.iter().zip(items) {
                let Some((visibility, body)) = item else {
                    continue;
                };
                let end = if head.ends_with('{') { "\n}" } else { "" };
                parts.push(format!(
                    "{head}\n{visibility} fn run() -> u8 {{ {body} }}{end}\n"
                ));
            }
            if reverse {
                parts.reverse();
            }
            parts.concat()
        };
        for (heads, told_apart) in &places {
            for (visibilities, bodies) in
                [["pub", "pub(crate)"], ["pub(crate)", "pub"], ["pub", "pub"]]
                    .iter()
                    .flat_map(|v| [[1, 1], [1, 2]].map(|b| (v, b)))
            {
                let old: [Run; 2] = [0, 1].map(|i| (visibilities[i], bodies[i]));
                let before = write(heads, old.map(Some), false);
                let later = |i: usize| {
                    let kept = ["pub", "pub(crate)", ""]
                        .into_iter()
                        .flat_map(move |v| [bodies[i], bodies[1 - i], 3].map(|b| Some((v, b))));
                    kept.chain([None])
                };
                for (first, second) in later(0).flat_map(|f| later(1).map(move |s| (f, s))) {
                    let new = [first, second];
                    let mut gone: Vec<&str> = [0, 1]
                        .into_iter()
                        .filter(|i| new[*i].is_none())
                        .map(|i| old[i].0)
                        .collect();
                    gone.sort_unstable();
                    let same = [0, 1].iter().filter(|i| new[**i] == Some(old[**i])).count();
                    for reverse in [false, true] {
                        let after = write(heads, new, reverse);
                        let (removed, unchanged) = removed_and_unchanged(&before, &after);
                        let case = format!("before:\n{before}\nafter:\n{after}");
                        if *told_apart {
                            assert_eq!((&removed, unchanged), (&gone, same), "{case}");
                        } else {
                            let public = |all: &[&str]| all.iter().filter(|v| **v == "pub").count();
                            assert_eq!(removed.len(), gone.len(), "{case}");
                            assert!(public(&removed) >= public(&gone), "{case}");
                        }
                    }
                }
            }
        }
    }

    type Told = Vec<(String, &'static str)>;

    /// The names that a change of `lib.rs` tells, and whether the code outside the
    /// symbols is the same.
    fn told_changes(before: &str, after: &str) -> (Told, bool) {
        let path = Path::new("lib.rs");
        let read = |text: &str| {
            let symbols = languages::parse_symbols(path, text).unwrap().unwrap();
            let facts = languages::syntax_facts(path, text).unwrap();
            assert!(!facts.has_errors, "{text}");
            (languages::split_reexports(path, text, symbols), facts)
        };
        let ((old, old_facts), (new, new_facts)) = (read(before), read(after));
        let old = Version::new(before, &old, &old_facts, false);
        let new = Version::new(after, &new, &new_facts, false);
        let result = compare_symbols(&old, &new, false);
        let mut told: Told = Vec::new();
        for sym in new.symbols {
            match result.symbol_changes.get(&symbol_id(sym)) {
                Some(SymbolChange::Unchanged) => {}
                Some(SymbolChange::Added) => told.push((sym.name.clone(), "added")),
                _ => told.push((sym.name.clone(), "modified")),
            }
        }
        told.extend(result.missing.iter().map(|s| (s.name.clone(), "removed")));
        told.sort();
        (told, old.outside() == new.outside())
    }

    /// 0783: a function comes, goes or changes beside a test of its name, in both
    /// orders of the two.
    #[test]
    fn a_test_never_stands_for_the_function_of_its_name() {
        const TEST: &str = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn f() { a(1); }\n}\n";
        const EDITED: &str = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn f() { a(2); }\n}\n";
        const HELPER: &str = "#[cfg(test)]\nmod tests {\n    fn f() { a(3); }\n}\n";
        const F: &str = "pub fn f() { a(3); }\n";
        const G: &str = "pub fn g() { a(3); }\n";
        const PRIVATE: &str = "fn f() { a(3); }\n";
        type Case = (
            [&'static str; 2],
            [&'static str; 2],
            &'static [(&'static str, &'static str)],
        );
        let cases: &[Case] = &[
            ([F, TEST], ["", TEST], &[("f", "removed")]),
            ([F, TEST], [G, TEST], &[("f", "removed"), ("g", "added")]),
            (["", TEST], [F, TEST], &[("f", "added")]),
            ([F, TEST], [F, EDITED], &[("f", "modified")]),
            ([F, TEST], [F, ""], &[]),
            ([F, ""], [F, TEST], &[("f", "added")]),
            (
                [F, TEST],
                ["", EDITED],
                &[("f", "modified"), ("f", "removed")],
            ),
            // The test is new, and the function is gone.
            ([F, ""], ["", TEST], &[("f", "added"), ("f", "removed")]),
            // Moved into the tests: nobody else could use a private one.
            ([PRIVATE, ""], ["", HELPER], &[("f", "modified")]),
            ([PRIVATE, ""], ["", TEST], &[("f", "added")]),
            (
                [F, ""],
                ["#[cfg(test)]\npub fn f() { a(3); }\n", ""],
                &[("f", "modified")],
            ),
        ];
        for (before, after, expected) in cases {
            let expected: Told = expected.iter().map(|(n, w)| (n.to_string(), *w)).collect();
            for reverse in [false, true] {
                let text = |parts: &[&str; 2]| {
                    let [first, second] = if reverse {
                        [parts[1], parts[0]]
                    } else {
                        *parts
                    };
                    format!("{first}{second}")
                };
                let (before, after) = (text(before), text(after));
                let mut told = told_changes(&before, &after).0;
                told.retain(|(name, _)| name != "tests");
                assert_eq!(told, expected, "{before}\n->\n{after}");
            }
        }
    }

    /// 0796: a helper gets its owner's name when a namesake comes, and loses it
    /// when that goes. It stays the same function.
    #[test]
    fn a_helper_that_is_renamed_by_a_namesake_is_not_removed() {
        const ONE: &str = "fn one() {\n    fn help() { a(1); }\n    help();\n}\n";
        const TWO: &str = "fn two() {\n    fn help() { b(2); }\n    help();\n}\n";
        const OUTSIDE: &str = "fn help() { c(3); }\n";
        type Parts = [&'static str; 2];
        type Case = (Parts, Parts, &'static [(&'static str, &'static str)]);
        // A second item of a known name is told as modified.
        let cases: [Case; 5] = [
            (
                [ONE, ""],
                [ONE, TWO],
                &[("help", "modified"), ("two", "added")],
            ),
            ([ONE, TWO], [ONE, ""], &[]),
            ([ONE, ""], [OUTSIDE, ONE], &[("help", "modified")]),
            ([OUTSIDE, ONE], [ONE, ""], &[]),
            ([ONE, TWO], [TWO, ONE], &[]),
        ];
        for (before, after, expected) in cases {
            let expected: Told = expected.iter().map(|(n, w)| (n.to_string(), *w)).collect();
            let (before, after) = (before.concat(), after.concat());
            let told = told_changes(&before, &after).0;
            assert_eq!(told, expected, "{before}\n->\n{after}");
        }
    }

    /// From one re-export to any other, or to none, exactly the names are told
    /// that came, went or changed.
    #[test]
    fn every_change_of_a_reexport_is_told_by_its_names() {
        // Texts with one meaning, and the names with what each stands for.
        type Meaning = (
            &'static [&'static str],
            &'static [(&'static str, &'static str)],
        );
        let meanings: &[Meaning] = &[
            (&[""], &[]),
            (
                &["pub use self::*;", "pub use self::{*};"],
                &[("self::*", "self")],
            ),
            (
                &["pub use crate::*;", "pub use crate::{*};"],
                &[("crate::*", "crate")],
            ),
            (
                &["pub use super::*;", "pub use super::{*};"],
                &[("super::*", "super")],
            ),
            (
                &["pub use super::super::*;"],
                &[("super::*", "super super")],
            ),
            (
                &[
                    "pub use super::{*, b};",
                    "pub use super::{b, *};",
                    "pub use super::*;\npub use super::b;",
                ],
                &[("super::*", "super"), ("b", "super b")],
            ),
            (
                &["pub(crate) use super::*;"],
                &[("super::*", "narrow super")],
            ),
            (
                &["#[cfg(unix)]\npub use super::*;"],
                &[("super::*", "unix super")],
            ),
            (&["pub use a;", "pub use {a};"], &[("a", "a")]),
            (&["pub use ::a;", "pub use ::{a};"], &[("a", "::a")]),
            (&["pub use a as b;"], &[("b", "a")]),
            (&["pub use a::{self};"], &[("a", "a self")]),
            (&["pub use a::*;", "pub use a::{*};"], &[("a::*", "a")]),
            (
                &["pub use ::a::*;", "pub use ::{a::*};"],
                &[("a::*", "::a")],
            ),
            (
                &["pub use a::b;", "pub use a::{b};", "pub use {a::{b,},};"],
                &[("b", "a b")],
            ),
            (
                &["pub use ::a::b;", "pub use ::{a::b};", "pub use ::a::{b};"],
                &[("b", "::a b")],
            ),
            (
                &["pub use crate::b;", "pub use crate::{b};"],
                &[("b", "crate b")],
            ),
            (&["pub use super::b;"], &[("b", "super b")]),
            (&["pub use a::r#b;"], &[("r#b", "a b")]),
            (&["pub use a::b as c;"], &[("c", "a b")]),
            (&["pub use a::b as _;"], &[("_", "a b")]),
            (
                &["pub use a::b::{c, d};", "pub use a::{b::{d, c}};"],
                &[("c", "a b c"), ("d", "a b d")],
            ),
            (
                &["pub(crate) use a::b;", "pub(/* why */ crate) use a::{b};"],
                &[("b", "narrow a b")],
            ),
            (&["pub(super) use a::b;"], &[("b", "less narrow a b")]),
            (&["pub(in crate::a) use a::b;"], &[("b", "in a b")]),
            (
                &[
                    "#[doc(hidden)]\npub use a::b;",
                    "#[doc(/* x */ hidden)]\npub use a::{b};",
                ],
                &[("b", "hidden a b")],
            ),
            (
                &[
                    "#[cfg(unix)]\npub use a::b;",
                    "#[cfg(/* x */ unix)]\npub use a::{b};",
                ],
                &[("b", "unix a b")],
            ),
            (
                &[
                    "#[cfg(unix)]\npub use super::{*, b};",
                    "#[cfg(unix)]\npub use super::{b, *};",
                ],
                &[("super::*", "unix super"), ("b", "unix super b")],
            ),
            (
                &["pub(crate) use super::{*, b};"],
                &[("super::*", "narrow super"), ("b", "narrow super b")],
            ),
        ];
        let file = |text: &str| format!("pub fn keep() {{}}\n{text}\npub fn last() {{}}\n");
        for (first, second) in meanings
            .iter()
            .flat_map(|first| meanings.iter().map(move |second| (first, second)))
        {
            let find = |names: &[(&str, &'static str)], name: &str| {
                names.iter().find(|n| n.0 == name).map(|n| n.1)
            };
            let mut expected: Told = Vec::new();
            for (name, now) in second.1 {
                match find(first.1, name) {
                    None => expected.push((name.to_string(), "added")),
                    Some(before) if before != *now => {
                        expected.push((name.to_string(), "modified"));
                    }
                    Some(_) => {}
                }
            }
            for (name, _) in first.1 {
                if find(second.1, name).is_none() {
                    expected.push((name.to_string(), "removed"));
                }
            }
            expected.sort();
            for (before, after) in first
                .0
                .iter()
                .flat_map(|before| second.0.iter().map(move |after| (before, after)))
            {
                let told = told_changes(&file(before), &file(after));
                assert_eq!(told, (expected.clone(), true), "{before}\n->\n{after}");
            }
        }
        // A private `use` and an empty list are no re-exported names.
        for (before, after) in [
            ("pub use super::*;", "use super::*;"),
            ("pub use a::b;", "use a::b;"),
            ("pub use a::{};", ""),
            ("pub use a::{};", "pub use a::b;"),
            ("pub use crate::{self};", ""),
        ] {
            let (told, _) = told_changes(&file(before), &file(after));
            assert!(
                told.iter().any(|t| t.1 == "removed"),
                "{before}\n->\n{after}"
            );
        }
    }

    /// Every way to write the same re-exports, crossed with every edit of one of
    /// them. The truth comes from the list of leaves, not from the text.
    #[test]
    fn every_edit_of_reexports_in_every_spelling_tells_the_changed_names() {
        // Attribute, visibility, path and alias.
        type Leaf = (&'static str, &'static str, &'static str, &'static str);
        let name = |leaf: &Leaf| match (leaf.3, leaf.2.rsplit_once("::")) {
            ("", Some((module, "self"))) => module.to_string(),
            ("", Some((_, "*"))) => leaf.2.to_string(),
            ("", Some((_, last))) => last.to_string(),
            (alias, _) => alias.to_string(),
        };
        let part = |path: &str, alias: &str| match alias {
            "" => path.to_string(),
            _ => format!("{path} as {alias}"),
        };
        let write = |leaves: &[Leaf], shape: usize| {
            let mut groups: Vec<(&str, &str, Vec<Leaf>)> = Vec::new();
            for leaf in leaves {
                match groups
                    .iter_mut()
                    .find(|g| shape > 0 && (g.0, g.1) == (leaf.0, leaf.1))
                {
                    Some(group) => group.2.push(*leaf),
                    None => groups.push((leaf.0, leaf.1, vec![*leaf])),
                }
            }
            let mut text = "impl T {\n    fn m() {}\n}\n".to_string();
            for (attribute, visibility, group) in groups {
                let nested = |leaf: &Leaf| {
                    let (module, last) = leaf.2.split_once("::").unwrap();
                    format!("{module}::{{{}}}", part(last, leaf.3))
                };
                let list = match shape {
                    // A declaration for each, one list, many lines, by module.
                    0 => group.iter().map(nested).collect::<Vec<_>>().join(", "),
                    1 | 2 => {
                        let all: Vec<_> = group.iter().map(|l| part(l.2, l.3)).collect();
                        if shape == 1 {
                            format!("{{{}}}", all.join(", "))
                        } else {
                            format!("{{\n    // why\n    {},\n}}", all.join(",\n    "))
                        }
                    }
                    _ => {
                        let mut modules: Vec<(&str, Vec<String>)> = Vec::new();
                        for leaf in &group {
                            let (module, last) = leaf.2.split_once("::").unwrap();
                            let last = part(last, leaf.3);
                            match modules.iter_mut().find(|m| m.0 == module) {
                                Some(known) => known.1.push(last),
                                None => modules.push((module, vec![last])),
                            }
                        }
                        let all: Vec<_> = modules
                            .iter()
                            .map(|(module, parts)| format!("{module}::{{{}}}", parts.join(", ")))
                            .collect();
                        format!("{{{}}}", all.join(", "))
                    }
                };
                text.push_str(&format!("{attribute}{visibility} use {list};\n"));
            }
            text
        };
        let base: [Leaf; 9] = [
            ("", "pub", "a::b", ""),
            ("", "pub", "a::c", "d"),
            ("", "pub", "a::self", ""),
            ("", "pub", "a::*", ""),
            ("", "pub", "a::T", ""),
            ("", "pub", "a::U", "_"),
            ("", "pub", "a::W", "_"),
            ("#[cfg(unix)]\n", "pub", "a::V", ""),
            ("", "pub(crate)", "z::y", ""),
        ];
        let new: Leaf = ("", "pub", "a::new", "");
        let mut edits: Vec<(Vec<Leaf>, Told)> = Vec::new();
        let mut reversed = base.to_vec();
        reversed.reverse();
        edits.push((base.to_vec(), Vec::new()));
        edits.push((reversed, Vec::new()));
        for at in 0..=base.len() {
            let mut leaves = base.to_vec();
            leaves.insert(at, new);
            edits.push((leaves, vec![("new".to_string(), "added")]));
        }
        for (at, leaf) in base.iter().enumerate() {
            let mut gone = base.to_vec();
            gone.remove(at);
            edits.push((gone, vec![(name(leaf), "removed")]));
            let other_path = leaf.2.replace("a::", "q::").replace("z::", "q::");
            let other_path: &'static str = Box::leak(other_path.into_boxed_str());
            let narrower = if leaf.1 == "pub" { "pub(crate)" } else { "pub" };
            for changed in [
                (leaf.0, leaf.1, other_path, leaf.3),
                (leaf.0, leaf.1, leaf.2, "other"),
                (leaf.0, narrower, leaf.2, leaf.3),
                ("#[cfg(windows)]\n", leaf.1, leaf.2, leaf.3),
            ] {
                if changed.3 == "other" && leaf.2 == "a::*" {
                    continue;
                }
                let mut leaves = base.to_vec();
                leaves[at] = changed;
                let expected = if name(&changed) == name(leaf) {
                    vec![(name(leaf), "modified")]
                } else {
                    let mut both = vec![(name(leaf), "removed"), (name(&changed), "added")];
                    both.sort();
                    both
                };
                edits.push((leaves, expected));
            }
        }
        for (leaves, expected) in &edits {
            for (from, to) in (0..4).flat_map(|from| (0..4).map(move |to| (from, to))) {
                let (before, after) = (write(&base, from), write(leaves, to));
                let (told, same_outside) = told_changes(&before, &after);
                let case = format!("before:\n{before}\nafter:\n{after}");
                assert_eq!(&told, expected, "{case}");
                assert!(same_outside, "{case}");
            }
        }
    }

    /// Each name of a `pub use` list is told by itself.
    #[test]
    fn an_edit_of_a_reexport_list_names_only_what_changed() {
        let module = "mod a {\n    pub fn b() {}\n}\n";
        for (before, after, mut expected) in [
            (
                "pub use a::b;",
                "pub use z::b;",
                vec!["Public symbol modified: b"],
            ),
            (
                "pub use a::b;",
                "pub use a::b as x;",
                vec!["Public symbol added: x", "Public symbol removed: b"],
            ),
            (
                "pub use a::b;",
                "pub use a::{b, c};",
                vec!["Public symbol added: c"],
            ),
            (
                "pub use a::{b, c};",
                "pub use a::{b, c, d};",
                vec!["Public symbol added: d"],
            ),
            (
                "pub use a::{b, c};",
                "pub use a::{d, b, c};",
                vec!["Public symbol added: d"],
            ),
            (
                "pub use a::{b, c};",
                "pub use a::{b};",
                vec!["Public symbol removed: c"],
            ),
            ("pub use a::{b, c};", "pub use a::{c, b};", vec![]),
            (
                "pub use a::{b, c};",
                "pub use a::{\n    b,\n    // why\n    c,\n};",
                vec![],
            ),
            ("pub use a::{b, c};", "pub use a::b;\npub use a::c;", vec![]),
            (
                "pub use a::{b, c};",
                "pub(crate) use a::{b, c};",
                vec!["Public symbol modified: b", "Public symbol modified: c"],
            ),
            (
                "pub use a::{b, c};",
                "pub use a::b;\npub(crate) use a::c;",
                vec!["Public symbol modified: c"],
            ),
            (
                "pub use a::{b, c};",
                "",
                vec!["Public symbol removed: b", "Public symbol removed: c"],
            ),
            (
                "pub(crate) use a::{b, c};",
                "pub(crate) use a::{b, c, d};",
                vec!["Internal symbol added: d"],
            ),
            (
                "pub(crate) use a::{b, c};",
                "pub use a::{b, c};",
                vec!["Public symbol modified: b", "Public symbol modified: c"],
            ),
            (
                "#[cfg(unix)]\npub use a::{b, c};\n#[cfg(windows)]\npub use z::b;",
                "#[cfg(unix)]\npub use a::{b, c, d};\n#[cfg(windows)]\npub use z::b;",
                vec!["Public symbol added: d"],
            ),
            (
                "#[cfg(unix)]\npub use a::{b, c};\n#[cfg(windows)]\npub(crate) use z::b;",
                "#[cfg(windows)]\npub(crate) use z::b;",
                vec!["Public symbol removed: b", "Public symbol removed: c"],
            ),
            (
                "#[cfg(unix)]\npub use a::{b, c};",
                "#[cfg(windows)]\npub use a::{b, c};",
                vec!["Public symbol modified: b", "Public symbol modified: c"],
            ),
            (
                "pub use a::*;",
                "pub use z::*;",
                vec!["Public symbol added: z::*", "Public symbol removed: a::*"],
            ),
            (
                "pub use a::{self, b as x, c as _};",
                "pub use a::{self, b as y, c as _};",
                vec!["Public symbol added: y", "Public symbol removed: x"],
            ),
            (
                "pub use {a::{b, c}, z::b as zb};",
                "pub use {a::{b, c, d}, z::b as zb};",
                vec!["Public symbol added: d"],
            ),
            // A re-export beside an `impl` of the same name.
            (
                "pub use a::T;\nimpl T {\n    fn m() {}\n}",
                "impl T {\n    fn m() {}\n}",
                vec!["Public symbol removed: T"],
            ),
        ] {
            let mut reasons = edit(
                "lib.rs",
                &format!("{module}{before}\n"),
                &format!("{module}{after}\n"),
            );
            reasons.sort_unstable();
            expected.sort_unstable();
            assert_eq!(reasons, expected, "{before}\n->\n{after}");
        }
        // A list that is no longer re-exported at all.
        let mut reasons = edit("lib.rs", "pub use a::{b, c};\n", "use a::{b, c};\n");
        reasons.sort_unstable();
        assert_eq!(
            reasons,
            [
                "Code outside known symbols changed: lib.rs",
                "Public symbol removed: b",
                "Public symbol removed: c"
            ]
        );
    }

    #[test]
    fn only_the_visibility_of_the_item_is_left_out() {
        for (item, bare) in [
            ("pub fn f() {}", "fn f() {}"),
            ("pub(crate) fn f() {}", "fn f() {}"),
            ("pub (in a::b) fn f() {}", "fn f() {}"),
            (
                "pub(super) struct S {\n    pub a: u8,",
                "struct S {\n    pub a: u8,",
            ),
            ("pub\nfn é() {}", "fn é() {}"),
            ("public()", "public()"),
            ("def run(pub):", "def run(pub):"),
        ] {
            assert_eq!(without_visibility(item), bare);
        }
        let text = "#[cfg(unix)]\n#[doc(alias = \"pub ]\\\"\")] #[a([1])]\npub fn f() {}";
        assert_eq!(
            attributes_and_item(text),
            (
                vec!["#[cfg(unix)]", "#[doc(alias = \"pub ]\\\"\")]", "#[a([1])]"],
                "pub fn f() {}"
            )
        );
        assert_eq!(attributes_and_item("#[open"), (vec![], "#[open"));
    }

    #[test]
    fn a_moved_item_beside_its_namesake_is_unchanged() {
        let item = "    pub fn run() -> u8 {\n        2\n    }";
        let before = format!("{item}\nmod b {{\n}}\n");
        let after = format!("mod b {{\n{item}\n}}\n");
        let reasons = edit("lib.rs", &before, &after);
        assert!(!reasons.iter().any(|r| r.contains("run")), "{reasons:?}");
    }

    #[test]
    fn an_edited_cfg_twin_does_not_change_the_other() {
        let before =
            "#[cfg(unix)]\npub(crate) struct S(u8);\n#[cfg(windows)]\npub(crate) struct S(u16);\n";
        let after = before.replace("pub(crate) struct S(u16)", "pub struct S(u16)");
        assert_eq!(
            edit("lib.rs", before, &after),
            vec!["Public symbol modified: S"]
        );
        assert_eq!(
            edit("lib.rs", &after, before),
            vec!["Public symbol modified: S"]
        );
    }

    #[test]
    fn unparseable_previous_version_claims_no_change() {
        let dir = repo_with("}}} ((( not rust\n");
        fs::write(dir.path().join("lib.rs"), "pub fn alpha() {}\n").unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert!(
            impact
                .texts()
                .contains(&"Public symbol in a changed file: alpha".to_string()),
            "{:?}",
            impact.texts()
        );
        assert!(!impact.texts().iter().any(|r| r.contains("added")));
    }

    /// Reasons after `file` changes from `before` to `after`.
    fn edit(file: &str, before: &str, after: &str) -> Vec<String> {
        let dir = tempdir().unwrap();
        git(dir.path(), &["init", "-b", "main"]);
        git(dir.path(), &["config", "core.autocrlf", "false"]);
        fs::write(dir.path().join(file), before).unwrap();
        git(dir.path(), &["add", file]);
        git(dir.path(), &["commit", "-m", "base", "--no-gpg-sign"]);
        fs::write(dir.path().join(file), after).unwrap();
        score(&loaded(dir.path(), file, "Modified", None)).texts()
    }

    #[test]
    fn edited_constant_beside_functions_is_reported() {
        let before = "pub const MAX_RETRIES: u32 = 3;\n\npub fn a() {}\n\npub fn b() {}\n";
        assert_eq!(
            edit("lib.rs", before, &before.replace("= 3", "= 30")),
            vec!["Code outside known symbols changed: lib.rs"]
        );
    }

    #[test]
    fn edited_macro_is_reported() {
        let before = "#[macro_export]\nmacro_rules! one {\n    () => {\n        1\n    };\n}\n\npub fn a() {}\n";
        assert_eq!(
            edit("lib.rs", before, &before.replace("        1", "        2")),
            vec!["Code outside known symbols changed: lib.rs"]
        );
    }

    #[test]
    fn file_of_constants_only_is_reported() {
        assert_eq!(
            edit(
                "config.ts",
                "export const X = 5;\n",
                "export const X = 50;\n"
            ),
            vec!["Code outside known symbols changed: config.ts"]
        );
    }

    #[test]
    fn decorator_above_exported_class_belongs_to_it() {
        let before = "@Controller('users')\nexport class UsersController {\n  list() {\n    return 1;\n  }\n}\n";
        assert_eq!(
            edit("users.ts", before, &before.replace("'users'", "'people'")),
            vec!["Public symbol modified: UsersController"]
        );
    }

    #[test]
    fn multi_line_decorator_belongs_to_its_function() {
        let before = "@router.get(\n    \"/users\",\n    response_model=A,\n)\ndef list_users():\n    return 1\n";
        assert_eq!(
            edit("routes.py", before, &before.replace("/users", "/people")),
            vec!["Handler changed: list_users"]
        );
    }

    #[test]
    fn default_export_keyword_is_a_change() {
        assert_eq!(
            edit(
                "lib.ts",
                "export function foo() {}\n",
                "export default function foo() {}\n"
            ),
            vec!["Public symbol modified: foo"]
        );
    }

    #[test]
    fn template_parameter_is_a_change() {
        let before = "template <typename T>\nint size_of() {\n    return 1;\n}\n";
        assert_eq!(
            edit(
                "lib.cpp",
                before,
                &before.replace("typename T>", "typename T, int N>")
            ),
            vec!["Public symbol modified: size_of"]
        );
    }

    #[test]
    fn comment_edits_and_moved_constants_give_nothing() {
        let commented = BASE.replace("    2", "    // why\n    2 // two");
        assert!(edit("lib.rs", BASE, &commented).is_empty());
        assert!(
            edit(
                "lib.rs",
                "const LIMIT: u32 = 1;\n\npub fn a() {}\n",
                "pub fn a() {}\n\nconst LIMIT: u32 = 1;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn edited_import_gives_the_file_reason() {
        let before = "use std::fs;\n\npub fn a() {}\n";
        assert_eq!(
            edit("lib.rs", before, &before.replace("std::fs", "std::io")),
            vec!["Code outside known symbols changed: lib.rs"]
        );
    }

    #[test]
    fn rename_with_unstaged_edit_is_read_through_the_rename_in_any_order() {
        let dir = repo_with(BASE);
        fs::remove_file(dir.path().join("lib.rs")).unwrap();
        fs::write(dir.path().join("new.rs"), BASE.replace("    2", "    20")).unwrap();
        for reversed in [false, true] {
            let mut packet = packet_for(dir.path(), "new.rs", "Renamed", Some("lib.rs"));
            let mut unstaged = packet_for(dir.path(), "new.rs", "Modified", None);
            packet.changes.append(&mut unstaged.changes);
            if reversed {
                packet.changes.reverse();
            }
            load(dir.path(), &mut packet);
            assert_eq!(score(&packet).texts(), vec!["Public symbol modified: beta"]);
        }
    }

    #[test]
    fn pure_rename_of_an_anonymous_default_export_gives_nothing() {
        let dir = tempdir().unwrap();
        git(dir.path(), &["init", "-b", "main"]);
        git(dir.path(), &["config", "core.autocrlf", "false"]);
        fs::write(dir.path().join("a.ts"), "export default () => 1;\n").unwrap();
        git(dir.path(), &["add", "a.ts"]);
        git(dir.path(), &["commit", "-m", "base", "--no-gpg-sign"]);
        git(dir.path(), &["mv", "a.ts", "b.ts"]);
        let impact = score(&loaded(dir.path(), "b.ts", "Renamed", Some("a.ts")));
        assert!(impact.texts().is_empty(), "{:?}", impact.texts());
    }

    #[test]
    fn inserted_go_constant_leaves_its_group_alone() {
        let before = "package p\n\nconst (\n\tStatusOK  = 200\n\tStatusBad = 400\n)\n";
        assert_eq!(
            edit(
                "lib.go",
                before,
                &before.replace("const (\n", "const (\n\tStatusNew = 100\n")
            ),
            vec!["Public symbol added: StatusNew"]
        );
    }

    #[test]
    fn inserted_cpp_method_leaves_the_one_below_alone() {
        let before = "class W {\npublic:\n  int a();\n  int b();\n};\n";
        let reasons = edit(
            "lib.cpp",
            before,
            &before.replace("public:\n", "public:\n  int n();\n"),
        );
        assert!(
            reasons.contains(&"Public symbol added: n".to_string()),
            "{reasons:?}"
        );
        assert!(
            !reasons
                .iter()
                .any(|r| r.ends_with(": a") || r.ends_with(": b")),
            "{reasons:?}"
        );
    }

    #[test]
    fn interface_field_is_not_part_of_the_method_below() {
        let before = "export interface S {\n  count: number\n  inc(): void\n}\n";
        assert_eq!(
            edit("lib.ts", before, &before.replace("number", "string")),
            vec!["Public symbol modified: S"]
        );
    }

    #[test]
    fn constant_without_semicolon_is_not_part_of_the_next_function() {
        let before = "const cache = new Map()\nexport function get() {}\n";
        assert_eq!(
            edit("lib.ts", before, &before.replace("new Map()", "new Set()")),
            vec!["Code outside known symbols changed: lib.ts"]
        );
        let private = "export const LIMIT = 5\nfunction helper() {}\n";
        assert_eq!(
            edit("lib.ts", private, &private.replace("= 5", "= 6")),
            vec!["Code outside known symbols changed: lib.ts"]
        );
    }

    #[test]
    fn inline_comment_is_no_change_but_a_string_blank_line_is() {
        let commented = "pub fn a() -> u32 {\n    f(/* x */ 1)\n}\n";
        assert!(edit("lib.rs", commented, &commented.replace("x", "force")).is_empty());
        let text = "pub fn a() -> &'static str {\n    \"x\n\ny\"\n}\n";
        assert_eq!(
            edit("lib.rs", text, &text.replace("x\n\ny", "x\ny")),
            vec!["Public symbol modified: a"]
        );
    }

    #[test]
    fn committed_change_is_compared_with_its_base() {
        let dir = repo_with(BASE);
        let base = git(dir.path(), &["rev-parse", "HEAD"]);
        fs::write(
            dir.path().join("lib.rs"),
            BASE.replace("pub fn beta() -> u32", "pub fn beta() -> u64"),
        )
        .unwrap();
        git(dir.path(), &["commit", "-am", "change", "--no-gpg-sign"]);

        let repo = crate::git::repo::open_repo(dir.path()).unwrap();
        let merge_base = crate::git::repo::merge_base_with_head(&repo, "HEAD~1");
        assert_eq!(merge_base.as_deref(), Some(base.as_str()));

        let mut packet = packet_for(dir.path(), "lib.rs", "Modified", None);
        packet.analysis_mode = "base_ref".to_string();
        packet.change_basis.base_commit = merge_base;

        let storage =
            StorageManager::init_from_conn(rusqlite::Connection::open_in_memory().unwrap());
        let config = Config::default();
        let context = EnrichmentContext {
            storage: &storage,
            config: &config,
            file_id_map: HashMap::new(),
            project_root: dir.path().to_path_buf(),
            warnings: Default::default(),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(120),
            skip_git_history_enrichment: false,
            history_budget: None,
            overall_deadline: None,
        };
        SignatureDeltaProvider
            .enrich(&context, &mut packet)
            .unwrap();

        assert_eq!(packet.signature_deltas.len(), 1);
        let reasons = score(&packet).texts();
        assert!(reasons.contains(&"Public symbol modified: beta".to_string()));
        assert!(!reasons.iter().any(|r| r.ends_with(": alpha")));
    }

    #[test]
    fn removed_public_function_keeps_its_weight() {
        let dir = repo_with(BASE);
        let gamma = "pub fn gamma() -> u32 {\n    3\n}\n\n";
        fs::write(dir.path().join("lib.rs"), BASE.replace(gamma, "")).unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.texts(), vec!["Public symbol removed: gamma"]);
        assert_eq!(impact.level(), Some(RiskLevel::Medium));
    }

    #[test]
    fn function_made_private_is_reported() {
        let dir = repo_with(BASE);
        fs::write(
            dir.path().join("lib.rs"),
            BASE.replace("pub fn beta", "fn beta"),
        )
        .unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.texts(), vec!["Public symbol modified: beta"]);
        assert_eq!(impact.level(), Some(RiskLevel::Medium));
    }

    #[test]
    fn renamed_function_is_one_removed_and_one_added() {
        let dir = repo_with(BASE);
        fs::write(
            dir.path().join("lib.rs"),
            BASE.replace("fn beta", "fn delta"),
        )
        .unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.texts().len(), 2, "{:?}", impact.texts());
        assert!(
            impact
                .texts()
                .contains(&"Public symbol added: delta".to_string())
        );
        assert!(
            impact
                .texts()
                .contains(&"Public symbol removed: beta".to_string())
        );
        // One added (low) and one removed: they do not add up (0819).
        assert_eq!(impact.level(), Some(RiskLevel::Medium));
    }

    #[test]
    fn unparseable_current_file_claims_no_removal() {
        let dir = repo_with(BASE);
        fs::write(dir.path().join("lib.rs"), "}}} ((( not rust\n").unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert!(
            impact
                .texts()
                .contains(&"Public symbol in a changed file: alpha".to_string()),
            "{:?}",
            impact.texts()
        );
        assert!(!impact.texts().iter().any(|r| r.contains("removed")));
    }

    #[test]
    fn range_run_without_a_base_is_unknown() {
        let dir = repo_with(BASE);
        let mut packet = packet_for(dir.path(), "lib.rs", "Modified", None);
        packet.analysis_mode = "base_ref".to_string();
        load(dir.path(), &mut packet);
        assert!(
            score(&packet)
                .texts()
                .contains(&"Public symbol in a changed file: alpha".to_string())
        );
    }
}
