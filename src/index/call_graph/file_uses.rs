//! What a file calls or names outside any function (0798), such as the value of
//! a constant, a test block or the last line of a script. Such a use has no
//! caller symbol, so it is no row of `structural_edges`.
//!
//! A full build and `watch` both go through [`FileUseCollector`], so they store
//! the same rows.

use crate::index::languages;
use crate::index::resolve::{
    Family, ResolveInput, ResolveResult, file_family, is_callable_kind, resolve_constructed,
    resolve_constructor, resolve_given, resolve_go, resolve_loaded, resolve_made,
    resolve_module_call, resolve_value, unlinked_call,
};
use std::cell::OnceCell;
use std::collections::HashSet;
use std::path::Path;

use super::builder::{CallerLookupRow, resolve_edge};
use super::types::{
    CallEdge, CallKind, ITSELF_EVIDENCE, LOADED_CALL, OWN_EVIDENCE, VALUE_EVIDENCE, constructed,
    stored_evidence, this_mark,
};

pub(crate) const INSERT_FILE_USE: &str = "INSERT OR IGNORE INTO file_uses \
     (file_id, callee_symbol_id, is_call, line, evidence) VALUES (?1, ?2, ?3, ?4, ?5)";

/// One row of `file_uses`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileUse {
    pub(crate) file_id: i64,
    pub(crate) callee_symbol_id: i64,
    /// Called there; `false` when only named.
    pub(crate) is_call: bool,
    pub(crate) line: i64,
    pub(crate) evidence: String,
}

/// The uses of one file. Give it the calls in the order of the extractor, calls
/// before names: the first use of a target is its row.
pub(crate) struct FileUseCollector<'c> {
    file_id: i64,
    path: &'c str,
    content: &'c str,
    /// Whether the extractor of the language tells "no function around".
    read: bool,
    seen: HashSet<i64>,
    /// Bytes of every function of the file; `None` when they cannot be read.
    functions: OnceCell<Option<Vec<(usize, usize)>>>,
    rows: Vec<FileUse>,
}

impl<'c> FileUseCollector<'c> {
    pub(crate) fn new(file_id: i64, path: &'c str, content: &'c str) -> Self {
        Self {
            file_id,
            path,
            content,
            read: matches!(
                file_family(path),
                Some(Family::Rust | Family::Script | Family::Python | Family::Go)
            ),
            seen: HashSet::new(),
            functions: OnceCell::new(),
            rows: Vec::new(),
        }
    }

    /// Whether `call`, which has no caller symbol, can be a use of the file.
    /// A named caller that the index does not have is a function all the same,
    /// so only the names that the extractors give without one count.
    pub(crate) fn takes(&self, call: &CallEdge) -> bool {
        self.read
            && matches!(
                call.caller_name.as_str(),
                "<module>" | "<arrow>" | "<package>" | "<func_literal>"
            )
    }

    /// Keeps `call` when it has a sure target, or twins (0880). `symbols` are
    /// those of the file, for a target that it defines itself.
    pub(crate) fn add(
        &mut self,
        call: &CallEdge,
        input: ResolveInput<'_>,
        symbols: &[CallerLookupRow],
    ) {
        for resolved in resolve_use(call, input).each() {
            let Some(callee_symbol_id) = resolved.callee_symbol_id else {
                continue;
            };
            if !self.seen.insert(callee_symbol_id)
                || (resolved.callee_file_id == Some(self.file_id)
                    && self.is_inside_function(callee_symbol_id, symbols))
            {
                continue;
            }
            self.rows.push(FileUse {
                file_id: self.file_id,
                callee_symbol_id,
                is_call: !call.evidence.starts_with(VALUE_EVIDENCE),
                line: line_of(self.content, call.at),
                evidence: stored_evidence(&call.evidence).to_string(),
            });
        }
    }

    pub(crate) fn into_rows(self) -> Vec<FileUse> {
        self.rows
    }

    /// Whether the file defines the symbol inside a function, also one that is
    /// no symbol, such as the callback of a test block. `true` when unsure.
    fn is_inside_function(&self, symbol_id: i64, symbols: &[CallerLookupRow]) -> bool {
        // Go has no function inside a function that is a symbol.
        if file_family(self.path) == Some(Family::Go) {
            return false;
        }
        let span = symbols
            .iter()
            .find(|row| {
                // A class that is made there is a target too (0899).
                row.id == symbol_id
                    && (is_callable_kind(&row.symbol_kind) || row.symbol_kind == "Class")
            })
            .and_then(|row| row.span)
            .and_then(|(start, end)| usize::try_from(start).ok().zip(usize::try_from(end).ok()));
        let functions = self
            .functions
            .get_or_init(|| languages::function_spans(Path::new(self.path), self.content));
        let (Some((start, end)), Some(functions)) = (span, functions) else {
            return true;
        };
        functions
            .iter()
            .any(|&(from, to)| from <= start && end <= to && (from, to) != (start, end))
    }
}

/// The target of a call or name outside any function. A name without a path
/// takes only what the file declares or imports: never the only function of
/// that name in the project, and no method of a value that nothing tells.
fn resolve_use(call: &CallEdge, input: ResolveInput<'_>) -> ResolveResult {
    let name = call.callee_name.as_str();
    // Go: a plain or a package call, never a method by its name (0863).
    if let Some(found) = resolve_go(&input, call, false) {
        return found;
    }
    // A value, unless an import gives the local its function (0817).
    if call.call_kind == CallKind::Dynamic {
        return resolve_given(&input)
            .or_else(|| resolve_constructor(&input, &call.evidence))
            .unwrap_or_else(|| unlinked_call(name));
    }
    // A path, a tag or a name handed over: the rules of a function's calls.
    if name.contains('.')
        || call.evidence.starts_with("jsx:")
        || call.evidence.starts_with(VALUE_EVIDENCE)
        || call.evidence.starts_with(LOADED_CALL)
        || call.evidence.ends_with(ITSELF_EVIDENCE)
        || call.evidence.ends_with(OWN_EVIDENCE)
        || this_mark(&call.evidence).is_some()
    {
        return resolve_edge(call, input);
    }
    // `x().name()`: only `require('./x').name()` and `new X().name()` say which
    // `name` it is.
    if call.call_kind == CallKind::MethodCall && call.evidence.starts_with("method_call:") {
        return resolve_made(&input)
            .or_else(|| resolve_loaded(&input, &call.evidence))
            .or_else(|| {
                let owner = constructed(&call.evidence)?;
                resolve_module_call(&input, true).or_else(|| resolve_constructed(&input, owner))
            })
            .unwrap_or_else(|| unlinked_call(name));
    }
    resolve_given(&input).unwrap_or_else(|| {
        let found = resolve_value(input);
        if found.callee_symbol_id.is_some() {
            return found;
        }
        resolve_constructor(&input, &call.evidence).unwrap_or(found)
    })
}

fn line_of(content: &str, at: Option<usize>) -> i64 {
    let bytes = content.as_bytes();
    let before = &bytes[..at.unwrap_or(0).min(bytes.len())];
    let breaks = before.iter().filter(|&&byte| byte == b'\n').count();
    i64::try_from(breaks + 1).unwrap_or(i64::MAX)
}
