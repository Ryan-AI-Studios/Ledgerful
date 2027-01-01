use crate::index::bindings::BindingInfo;
use crate::index::call_facts::{GLOBS_IN, INLINE_MODULES};
use crate::index::content_cache::load_indexed_source;
use crate::index::languages;
use crate::index::nesting::{Holder, Item, Nesting, type_of_method};
use crate::index::orchestrator::lifecycle::is_supported_code_source_path;
use crate::index::parallel_steps::map_in_order;
use crate::index::resolve::{
    Around, Family, FileFacts, ImportIndex, Imports, Reach, ResolveCandidate, ResolveInput,
    ResolveResult, RustFacts, build_resolve_maps, file_facts, file_family, has_method,
    is_callable_kind, resolve_callee, resolve_candidate_from_row, resolve_constructed,
    resolve_constructor, resolve_given, resolve_go, resolve_imported_object, resolve_itself,
    resolve_java, resolve_loaded, resolve_made, resolve_member, resolve_module_call,
    resolve_on_object, resolve_order, resolve_own_name, resolve_required, resolve_script_method,
    resolve_tag, resolve_this, resolve_value, rust_method_call, unlinked_call,
};
use crate::index::symbols::{Symbol, SymbolKind};
use crate::index::types::{ProjectSymbol, symbol_to_project_symbol};
use crate::state::storage::StorageManager;
use miette::{IntoDiagnostic, Result};
use rusqlite::TransactionBehavior;
use std::cell::OnceCell;
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use tracing::{debug, info, warn};

use super::file_uses::{FileUse, FileUseCollector};
use super::persist::{EdgeRow, clear_native_structural_edges, insert_edges, insert_file_uses};
use super::receivers::Receivers;
use super::sight::Sight;
use super::state;
use super::types::{
    ABOVE_EVIDENCE, CallEdge, CallGraphStats, CallKind, EXPRESSION_EVIDENCE, ITSELF_EVIDENCE,
    LOADED_CALL, OWN_EVIDENCE, ResolutionStatus, VALUE_EVIDENCE, constructed, init_mark,
    order_mark, stored_evidence, this_mark,
};

/// The columns of a `project_symbols` row that the edges of its file need.
struct FileSymbolRow {
    id: i64,
    name: String,
    kind: String,
    is_public: bool,
    qualified_name: String,
    span: Option<(i64, i64)>,
}

/// What the calls of one file are resolved against, loaded before the files.
struct CallContext {
    symbols_by_file: HashMap<i64, Vec<FileSymbolRow>>,
    /// symbol_id -> is_public (edge-cap priority)
    symbol_id_to_public: HashMap<i64, bool>,
    candidates_by_bare: HashMap<String, Vec<ResolveCandidate>>,
    candidates_by_qn: HashMap<String, Vec<ResolveCandidate>>,
    module_path_by_file: HashMap<i64, String>,
    bindings_by_file: HashMap<i64, HashMap<String, BindingInfo>>,
    files: FileFacts,
    imports: ImportIndex,
    rust_facts: RustFacts,
}

/// What one file gave.
enum FileCalls {
    Unreadable(std::io::Error),
    /// Read, but there is nothing to attach a call to.
    NoSymbols,
    Failed(miette::Report),
    /// The edges, and the uses outside any function (0798).
    Rows(Vec<EdgeRow>, Vec<FileUse>),
}

impl CallContext {
    /// The edges of one file, those over the cap marked, and what it uses
    /// outside any function.
    fn file_rows(
        &self,
        file_id: i64,
        file_path: &str,
        content: &str,
    ) -> Result<(Vec<EdgeRow>, Vec<FileUse>)> {
        let path = Path::new(file_path);
        let file_symbols = self
            .symbols_by_file
            .get(&file_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        // Build Symbol structs for the language extractors (pass through real QN)
        let sym_vec: Vec<Symbol> = file_symbols
            .iter()
            .map(|row| {
                let qualified_name =
                    if row.qualified_name.is_empty() || row.qualified_name == row.name {
                        None
                    } else {
                        Some(row.qualified_name.clone())
                    };
                Symbol {
                    name: row.name.clone(),
                    kind: parse_symbol_kind(&row.kind),
                    is_public: row.is_public,
                    cognitive_complexity: None,
                    cyclomatic_complexity: None,
                    line_start: None,
                    line_end: None,
                    qualified_name,
                    byte_start: None,
                    byte_end: None,
                    entrypoint_kind: None,
                    metadata: std::collections::BTreeMap::new(),
                }
            })
            .collect();

        let calls = languages::extract_calls(path, content, &sym_vec)?;

        let lookup_rows: Vec<CallerLookupRow> = file_symbols
            .iter()
            .map(|row| CallerLookupRow {
                id: row.id,
                symbol_name: row.name.clone(),
                qualified_name: row.qualified_name.clone(),
                symbol_kind: row.kind.clone(),
                span: row.span,
            })
            .collect();

        let written = OnceCell::new();
        let nesting = OnceCell::new();
        let callers = CallerIndex::new(&lookup_rows);
        let sight = Sight::new(path, content, &lookup_rows);
        let receivers = Receivers::new(file_path, content);

        // Collect edges with their public-ness for sorting/capping
        let mut file_edges: Vec<EdgeRow> = Vec::new();
        let mut linked = HashSet::new();
        let mut uses = FileUseCollector::new(file_id, file_path, content);

        for call_edge in &calls {
            let caller = lookup_caller_id(&call_edge.caller_name, call_edge.at, &callers, || {
                written.get_or_init(|| written_symbols(path, content))
            });
            if caller.is_none() && !uses.takes(call_edge) {
                continue;
            }

            let empty_bindings = HashMap::new();
            let caller_bindings = self
                .bindings_by_file
                .get(&file_id)
                .unwrap_or(&empty_bindings);
            let caller_module = self.module_path_by_file.get(&file_id);
            let inline = needs_module(call_edge, caller_bindings);
            let around = around_call(&callers, call_edge.at, inline, &nesting, || {
                written.get_or_init(|| written_symbols(path, content))
            });
            let (receiver, hidden) = receivers.of(call_edge);
            let given = receivers.of_plain(call_edge);
            let (class_from, shadowed) = receivers.of_class(call_edge);
            let made = receivers.made(call_edge, |method| {
                has_method(&self.candidates_by_bare, method)
            });
            let mut reach = Reach::of(&self.rust_facts, call_edge, &around);
            reach.receiver = &receiver;
            reach.hidden = hidden;
            reach.given = &given;
            reach.class_from = &class_from;
            reach.hidden.class |= shadowed;
            reach.hidden.declared =
                receivers.declares(call_edge, |row| caller_bindings.contains_key(row));
            reach.made = made.as_ref();
            let object = receivers.object(call_edge);
            reach.object = object.as_ref();
            if sight.hides(&call_edge.callee_name, call_edge.at, || {
                written.get_or_init(|| written_symbols(path, content))
            }) {
                reach.unseen = Some(&call_edge.callee_name);
            }
            let input = ResolveInput {
                callee_name: &call_edge.callee_name,
                caller_file_id: file_id,
                candidates_by_bare_name: &self.candidates_by_bare,
                candidates_by_qualified: &self.candidates_by_qn,
                caller_module_path: caller_module.map(String::as_str),
                caller_bindings,
                module_path_by_file: &self.module_path_by_file,
                rust_method_call: rust_method_call(call_edge, file_id, &self.files),
                files: &self.files,
                imports: Some(Imports {
                    index: &self.imports,
                    bindings: &self.bindings_by_file,
                }),
                reach: Some(reach),
            };
            let Some(caller_symbol_id) = caller else {
                uses.add(call_edge, input, &lookup_rows);
                continue;
            };
            let caller_is_public = self
                .symbol_id_to_public
                .get(&caller_symbol_id)
                .copied()
                .unwrap_or(false);
            for resolved in resolve_edge(call_edge, input).each() {
                if !keeps_row(call_edge, caller_symbol_id, &resolved, &mut linked) {
                    continue;
                }

                let callee_is_public = resolved
                    .callee_symbol_id
                    .and_then(|cid| self.symbol_id_to_public.get(&cid).copied())
                    .unwrap_or(false);

                let kind = call_edge.row_kind(resolved.callee_symbol_id.is_some());
                let confidence = kind.default_confidence();

                file_edges.push(EdgeRow {
                    caller_symbol_id,
                    caller_file_id: file_id,
                    callee_symbol_id: resolved.callee_symbol_id,
                    callee_file_id: resolved.callee_file_id,
                    unresolved_callee: resolved.unresolved_callee,
                    call_kind: kind.as_str().to_string(),
                    resolution_status: resolved.status.as_str().to_string(),
                    confidence,
                    evidence: stored_evidence(&call_edge.evidence).to_string(),
                    // Used for sorting/cap prioritization:
                    public_priority: caller_is_public || callee_is_public,
                });
            }
        }

        // 5. Edge cap: if > 50,000 edges per file, sort by public priority first
        if file_edges.len() > EDGE_CAP_PER_FILE {
            // Calls first, so that a value never pushes one over the cap; then
            // public-caller or public-callee first (true > false).
            file_edges.sort_by_key(|b| {
                (
                    b.evidence.starts_with(VALUE_EVIDENCE),
                    std::cmp::Reverse(b.public_priority),
                )
            });
            // A value over the cap gets no row: each one is a sure link.
            let calls = file_edges
                .iter()
                .filter(|e| !e.evidence.starts_with(VALUE_EVIDENCE))
                .count();
            file_edges.truncate(calls.max(EDGE_CAP_PER_FILE));
            // Keep all edges but mark overflow as CAPPED
            for edge in file_edges.iter_mut().skip(EDGE_CAP_PER_FILE) {
                edge.resolution_status = ResolutionStatus::Capped.as_str().to_string();
            }
        }
        Ok((file_edges, uses.into_rows()))
    }
}

/// All symbols of a file, also those that share a row.
fn written_symbols(path: &Path, content: &str) -> Vec<CallerLookupRow> {
    match languages::parse_symbols(path, content) {
        Ok(symbols) => symbols
            .unwrap_or_default()
            .iter()
            .map(|symbol| CallerLookupRow::written(&symbol_to_project_symbol(symbol, 0, "")))
            .collect(),
        Err(error) => {
            debug!(path = %path.display(), %error, "symbols could not be read again");
            Vec::new()
        }
    }
}

/// A symbol that a call can belong to: a `project_symbols` row, or a symbol as
/// the file has it, with the id 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallerLookupRow {
    pub id: i64,
    pub symbol_name: String,
    pub qualified_name: String,
    pub symbol_kind: String,
    /// `byte_start` and `byte_end`, the end exclusive.
    pub span: Option<(i64, i64)>,
}

impl CallerLookupRow {
    fn item(&self) -> Option<Item<'_>> {
        let holder = match self.symbol_kind.as_str() {
            "Module" => Holder::Module,
            "Function" | "Method" => Holder::Function,
            _ => return None,
        };
        Some(Item {
            holder,
            name: &self.symbol_name,
            type_name: type_of_method(&self.symbol_name, &self.qualified_name),
            span: self.span?,
        })
    }

    pub(crate) fn written(symbol: &ProjectSymbol) -> Self {
        Self {
            id: 0,
            symbol_name: symbol.symbol_name.clone(),
            qualified_name: symbol.qualified_name.clone(),
            symbol_kind: symbol.symbol_kind.clone(),
            span: symbol
                .byte_start
                .map(i64::from)
                .zip(symbol.byte_end.map(i64::from)),
        }
    }
}

/// The smallest of some rows around each byte, read once for many questions.
struct Spans<'r> {
    /// Where the answer changes, in order, with the row from there on.
    steps: Vec<(i64, Option<&'r CallerLookupRow>)>,
}

impl<'r> Spans<'r> {
    /// Of rows of one size the highest id wins, and of one id the first.
    fn new(rows: &[&'r CallerLookupRow]) -> Self {
        let mut changes = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            if let Some((start, end)) = row.span
                && start < end
            {
                changes.push((start, true, i));
                changes.push((end, false, i));
            }
        }
        changes.sort_unstable_by_key(|&(at, ..)| at);
        let mut open = BTreeSet::new();
        let mut steps = Vec::new();
        let mut changes = changes.into_iter().peekable();
        while let Some(&(at, ..)) = changes.peek() {
            while let Some((_, opens, i)) = changes.next_if(|change| change.0 == at) {
                let (start, end) = rows[i].span.unwrap_or_default();
                let key = (end - start, Reverse(rows[i].id), i);
                if opens {
                    open.insert(key);
                } else {
                    open.remove(&key);
                }
            }
            steps.push((at, open.first().map(|&(_, _, i)| rows[i])));
        }
        Self { steps }
    }

    fn around(&self, at: i64) -> Option<&'r CallerLookupRow> {
        let after = self.steps.partition_point(|step| step.0 <= at);
        self.steps[..after].last().and_then(|step| step.1)
    }
}

/// The rows of each name, in their order.
fn by_key<'r>(
    rows: impl Iterator<Item = &'r CallerLookupRow>,
    key: impl Fn(&'r CallerLookupRow) -> &'r str,
) -> HashMap<&'r str, Vec<&'r CallerLookupRow>> {
    let mut groups: HashMap<&'r str, Vec<&'r CallerLookupRow>> = HashMap::new();
    for row in rows {
        groups.entry(key(row)).or_default().push(row);
    }
    groups
}

/// The functions of one name in a file.
struct Namesakes<'r> {
    /// The id of the last.
    last: i64,
    count: usize,
    spans: Spans<'r>,
}

fn namesakes<'r>(
    groups: HashMap<&'r str, Vec<&'r CallerLookupRow>>,
) -> HashMap<&'r str, Namesakes<'r>> {
    groups
        .into_iter()
        .filter_map(|(name, rows)| {
            let found = Namesakes {
                last: rows.last()?.id,
                count: rows.len(),
                spans: Spans::new(&rows),
            };
            Some((name, found))
        })
        .collect()
}

/// The rows of one file by what is asked of them for each call, so that a long
/// file is not read again for each.
pub(crate) struct CallerIndex<'r, 'w> {
    /// Functions by `symbol_name`.
    by_name: HashMap<&'r str, Namesakes<'r>>,
    /// Functions by `qualified_name`.
    by_qualified: HashMap<&'r str, Namesakes<'r>>,
    functions: Spans<'r>,
    /// The id of the last row of each `symbol_name`, of any kind.
    last_of_name: HashMap<&'r str, i64>,
    /// The id of the last function of a name, qualified name and kind.
    last_alike: HashMap<(&'r str, &'r str, &'r str), i64>,
    /// Whether a qualified name has `::`.
    namespaced: bool,
    /// All symbols of the file by name, read when first asked.
    written: OnceCell<HashMap<&'w str, Spans<'w>>>,
}

impl<'r> CallerIndex<'r, '_> {
    pub(crate) fn new(rows: &'r [CallerLookupRow]) -> Self {
        let functions: Vec<&CallerLookupRow> = rows
            .iter()
            .filter(|row| is_callable_kind(&row.symbol_kind))
            .collect();
        Self {
            by_name: namesakes(by_key(functions.iter().copied(), |row| {
                row.symbol_name.as_str()
            })),
            by_qualified: namesakes(by_key(functions.iter().copied(), |row| {
                row.qualified_name.as_str()
            })),
            last_of_name: rows
                .iter()
                .map(|row| (row.symbol_name.as_str(), row.id))
                .collect(),
            last_alike: functions
                .iter()
                .map(|row| {
                    let key = (
                        row.symbol_name.as_str(),
                        row.qualified_name.as_str(),
                        row.symbol_kind.as_str(),
                    );
                    (key, row.id)
                })
                .collect(),
            namespaced: rows.iter().any(|row| row.qualified_name.contains("::")),
            functions: Spans::new(&functions),
            written: OnceCell::new(),
        }
    }
}

/// Whether the target of `call` depends on the inline module that it is in: a
/// `use` of the file needs it (0800), its globs do not stand at its top, or a Rust
/// path is read from there (0806).
pub(crate) fn needs_module(call: &CallEdge, bindings: &HashMap<String, BindingInfo>) -> bool {
    if bindings.contains_key(INLINE_MODULES) || bindings.contains_key(GLOBS_IN) {
        return true;
    }
    let name = call.callee_name.replace("::", ".");
    let Some((first, _)) = name.split_once('.') else {
        return false;
    };
    let from_here = matches!(first, "self" | "super")
        || (first != "crate"
            && !first.starts_with(char::is_uppercase)
            && bindings.get(first).is_none_or(|binding| binding.is_local));
    from_here
        && bindings
            .values()
            .any(|binding| binding.binding_kind == "mod_inline")
}

/// What is around the byte `at`. Empty when no function of the file has the
/// name of what is around it before its own and the target does not depend on the
/// module (`inline`, see [`needs_module`]), as nothing needs it then.
///
/// `written` gives all symbols of the file: two modules `tests` share a row.
/// `nesting` keeps what is read from them for the other calls of the file.
pub(crate) fn around_call<'w>(
    callers: &CallerIndex<'_, '_>,
    at: Option<usize>,
    inline: bool,
    nesting: &OnceCell<Nesting<'w>>,
    written: impl FnOnce() -> &'w [CallerLookupRow],
) -> Around {
    let Some(at) = at.and_then(|at| i64::try_from(at).ok()) else {
        return Around::default();
    };
    if !callers.namespaced && !inline {
        return Around::default();
    }
    nesting
        .get_or_init(|| Nesting::new(written().iter().filter_map(CallerLookupRow::item)))
        .around(at)
}

/// The target of a call. A method that is called on an object goes to that of
/// the object's class when nothing else links it, and Python's `Kit().run()`,
/// whose callee is `run` alone, goes there first (0845), as does any other callee
/// of one name, such as that of `this.repo?.run()` (0847). In doubt the call
/// stays as the other rules leave it. A call on a class that is surely that of
/// the name also replaces `AMBIGUOUS` (0850).
pub(crate) fn resolve_edge(call: &CallEdge, input: ResolveInput<'_>) -> ResolveResult {
    // Java has its own rules, and no lookup by name after them (0870).
    if let Some(found) = resolve_java(&input, call) {
        return found;
    }
    let bare = !call.callee_name.contains('.');
    if bare && let Some(found) = resolve_made(&input) {
        return found;
    }
    let on_class = input
        .reach
        .and_then(|reach| reach.made)
        .is_some_and(|made| made.on_class);
    let found = resolve_by_evidence(call, input);
    let open = match found.status {
        ResolutionStatus::Unresolved => true,
        ResolutionStatus::Ambiguous => on_class,
        _ => false,
    };
    if bare || !open {
        return found;
    }
    resolve_made(&input)
        .or_else(|| resolve_member(&input, call))
        // `self.name()` by the order of Python through all classes above (0906).
        .or_else(|| resolve_order(&input, order_mark(&call.evidence)?.1))
        // `logger.info()` of an object that another module makes (0911).
        .or_else(|| resolve_imported_object(&input, call))
        .unwrap_or(found)
}

/// The target of a call. A construction that has none as it is written goes to
/// the constructor of its class (0822). `super(..)` and `super().__init__()`
/// with a mark go only there. `self.name()` and `super().name()` of Python go
/// only where their mark says (0823), and `x().name()` only by the class (0908).
fn resolve_by_evidence(call: &CallEdge, input: ResolveInput<'_>) -> ResolveResult {
    let constructor = || resolve_constructor(&input, &call.evidence);
    if init_mark(&call.evidence).is_some()
        && (call.callee_name == "super" || call.evidence.starts_with("method_call:"))
    {
        return constructor().unwrap_or_else(|| unlinked_call(&call.callee_name));
    }
    // Nor is a call on a call or a literal of Python (0908): `made` has been
    // asked for its class before. A script can still load the module there.
    let python = call.caller_file.to_str().and_then(file_family) == Some(Family::Python);
    if call.evidence.ends_with(ABOVE_EVIDENCE)
        || (python && call.evidence.ends_with(EXPRESSION_EVIDENCE))
    {
        return unlinked_call(&call.callee_name);
    }
    // `self.Kit()` without a method is no construction of an imported `Kit`.
    if this_mark(&call.evidence).is_some() && python {
        return resolve_written(call, input);
    }
    let found = resolve_written(call, input);
    if found.callee_symbol_id.is_some() {
        return found;
    }
    constructor().unwrap_or(found)
}

/// The target of a call as it is written: none for a value of the name, for a JSX tag only a
/// function that the file declares or imports, or that of `ns.Row()` for
/// `<ns.Row />`, and for `x().name()` in a script or in Python only a method.
fn resolve_written(call: &CallEdge, input: ResolveInput<'_>) -> ResolveResult {
    // Go has its own rules (0863).
    if let Some(found) = resolve_go(&input, call, true) {
        return found;
    }
    // What an import gives goes before what the name says (0817).
    if let Some(found) = resolve_given(&input) {
        return found;
    }
    match call.call_kind {
        CallKind::Dynamic => unlinked_call(&call.callee_name),
        _ if call.evidence.starts_with(LOADED_CALL) => {
            let module = call.evidence.strip_prefix(LOADED_CALL);
            resolve_required(&input, module.unwrap_or_default())
        }
        _ if call.evidence.ends_with(ITSELF_EVIDENCE) => resolve_itself(input),
        _ if call.evidence.ends_with(OWN_EVIDENCE) => resolve_own_name(&input),
        _ if this_mark(&call.evidence).is_some() => resolve_this(&input, &call.evidence),
        // A use of `self.name` that only the order of the classes says (0906):
        // never that of another name, as without its mark it was no use at all.
        CallKind::Direct
            if call.evidence.starts_with(VALUE_EVIDENCE)
                && order_mark(&call.evidence).is_some() =>
        {
            unlinked_call(&call.callee_name)
        }
        CallKind::Direct if call.evidence.starts_with(VALUE_EVIDENCE) => resolve_value(input),
        CallKind::Direct if call.evidence.starts_with("jsx:") => resolve_tag(&input),
        // `<UI.Box />` goes where `UI.Box()` does when an import says which `UI`
        // it is, else nowhere (0817).
        _ if call.evidence.starts_with("jsx:") => {
            resolve_module_call(&input, false).unwrap_or_else(|| unlinked_call(&call.callee_name))
        }
        CallKind::MethodCall if call.evidence.starts_with("method_call:") => {
            // A module of the project says where the call goes (0803).
            let found = resolve_module_call(&input, constructed(&call.evidence).is_some())
                .or_else(|| resolve_loaded(&input, &call.evidence))
                .or_else(|| resolve_constructed(&input, constructed(&call.evidence)?));
            // A call on a construction or on another call of a script is linked
            // by its class or not at all (0907).
            let by_class = constructed(&call.evidence).is_some()
                || call.evidence.ends_with(EXPRESSION_EVIDENCE);
            found.unwrap_or_else(|| {
                if by_class {
                    return unlinked_call(&call.callee_name);
                }
                resolve_script_method(&input).unwrap_or_else(|| resolve_on_object(input))
            })
        }
        _ => resolve_callee(input),
    }
}

/// Whether the row of `call` is written. A function handed over by name has a
/// row only with a target that the caller has no other row of. The calls of a
/// file come before its values, so `linked` holds them by then.
pub(crate) fn keeps_row(
    call: &CallEdge,
    caller_symbol_id: i64,
    resolved: &ResolveResult,
    linked: &mut HashSet<(i64, i64)>,
) -> bool {
    let new = resolved
        .callee_symbol_id
        .is_some_and(|callee| linked.insert((caller_symbol_id, callee)));
    new || !call.evidence.starts_with(VALUE_EVIDENCE)
}

/// The indexed function that a call at the byte `at` belongs to, when its
/// enclosing function is called `caller_name`.
///
/// Dotted names match `qualified_name`, undotted ones `symbol_name`, both on a
/// callable kind: a C++ class has the name of its constructors. When the file has
/// no function of an undotted name (a closure, a handler inside a component), the
/// innermost function around the call is taken, else the last symbol of the name.
/// Several functions of a file can have it (`new` of two types), so the
/// position decides:
/// 1. the innermost function of the name around the call;
/// 2. the innermost function around it, when the one of that name is nested in
///    it and not indexed;
/// 3. the row with the qualified name of the function in `written`, all symbols
///    of the file: functions with one qualified name share a row, which has the
///    position of the last;
/// 4. the last function of the name.
pub(crate) fn lookup_caller_id<'w>(
    caller_name: &str,
    at: Option<usize>,
    callers: &CallerIndex<'_, 'w>,
    written: impl FnOnce() -> &'w [CallerLookupRow],
) -> Option<i64> {
    let dotted = caller_name.contains('.');
    let named = if dotted {
        callers.by_qualified.get(caller_name)
    } else {
        callers.by_name.get(caller_name)
    };
    let at = at.and_then(|at| i64::try_from(at).ok());
    let around = |at| callers.functions.around(at).map(|row| row.id);
    let Some(named) = named else {
        if dotted {
            return None;
        }
        return at
            .and_then(around)
            .or_else(|| callers.last_of_name.get(caller_name).copied());
    };
    let last = named.last;
    let Some(at) = at else {
        return Some(last);
    };
    if let Some(row) = named.spans.around(at) {
        return Some(row.id);
    }
    if dotted {
        return Some(last);
    }
    if let Some(id) = around(at) {
        return Some(id);
    }
    if named.count == 1 {
        return Some(last);
    }
    let own = callers
        .written
        .get_or_init(|| {
            by_key(written().iter(), |symbol| symbol.symbol_name.as_str())
                .into_iter()
                .map(|(name, symbols)| (name, Spans::new(&symbols)))
                .collect()
        })
        .get(caller_name)
        .and_then(|symbols| symbols.around(at));
    let shared = own.and_then(|own| {
        callers.last_alike.get(&(
            caller_name,
            own.qualified_name.as_str(),
            own.symbol_kind.as_str(),
        ))
    });
    Some(shared.copied().unwrap_or(last))
}

pub struct CallGraphBuilder<'a> {
    storage: &'a StorageManager,
    repo_path: PathBuf,
    content_cache: Option<&'a HashMap<String, Arc<str>>>,
}

const EDGE_CAP_PER_FILE: usize = 50_000;
/// A build that another writer overtakes starts over this many times in total.
const BUILD_ATTEMPTS: usize = 2;

// Test seam fired after the symbols and files were read and before the write
// lock is taken, so a test can play another writer at that point.
#[cfg(test)]
thread_local! {
    pub(super) static BEFORE_WRITE_LOCK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Also fired by the build of the links to tests.
#[cfg(test)]
pub(crate) fn before_write_lock() {
    BEFORE_WRITE_LOCK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
}

impl<'a> CallGraphBuilder<'a> {
    pub fn new(storage: &'a StorageManager, repo_path: PathBuf) -> Self {
        Self {
            storage,
            repo_path,
            content_cache: None,
        }
    }

    pub fn with_content_cache(mut self, cache: &'a HashMap<String, Arc<str>>) -> Self {
        self.content_cache = Some(cache);
        self
    }

    /// Rebuild the native edges and record the graph as complete, unless the
    /// calls of an indexed code file could not be read. If another writer changes the index
    /// twice while this runs, the old edges stay and the graph is not complete.
    pub fn build(&self) -> Result<CallGraphStats> {
        self.build_after(|| Ok(()))
    }

    /// [`Self::build`] with a step that prepares the symbols. It runs again when
    /// the build starts over, and its time counts as build time.
    pub(crate) fn build_after(
        &self,
        mut prepare: impl FnMut() -> Result<()>,
    ) -> Result<CallGraphStats> {
        for attempt in 0..BUILD_ATTEMPTS {
            // After another writer's change the cache may be out of date.
            let cache = if attempt == 0 {
                self.content_cache
            } else {
                None
            };
            if let Some(stats) = self.build_once(cache, &mut prepare)? {
                return Ok(stats);
            }
        }
        warn!(
            target: "cli_summary",
            "Call graph not rebuilt: the index changed during the build. Run `ledgerful index --incremental` again."
        );
        Ok(CallGraphStats {
            total_edges: 0,
            resolved_edges: 0,
            unresolved_edges: 0,
            ambiguous_edges: 0,
            files_processed: 0,
            files_skipped: 0,
        })
    }

    /// `None` when the index changed between the read and the write lock.
    fn build_once(
        &self,
        content_cache: Option<&HashMap<String, Arc<str>>>,
        prepare: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<CallGraphStats>> {
        let conn = self.storage.get_connection();
        let started = Instant::now();
        // Read before the symbols: a later writer changes this value.
        let generation = state::generation(conn)?;
        prepare()?;

        // 1. Query all project_symbols first. Without symbols, leftover natives
        // are not deleted: there is nothing to rebuild from.
        let mut stmt = conn
            .prepare(
                "SELECT id, file_id, symbol_name, symbol_kind, is_public, qualified_name, \
                        metadata, byte_start, byte_end \
                 FROM project_symbols",
            )
            .into_diagnostic()?;

        #[allow(clippy::type_complexity)]
        let symbol_rows: Vec<(
            i64,
            i64,
            String,
            String,
            bool,
            String,
            Option<String>,
            Option<(i64, i64)>,
        )> = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i32>(4)? != 0,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<i64>>(7)?.zip(row.get(8)?),
                ))
            })
            .into_diagnostic()?
            .collect::<Result<Vec<_>, _>>()
            .into_diagnostic()?;

        drop(stmt);

        // 2. Query all project_files
        let mut file_stmt = conn
            .prepare("SELECT id, file_path, parse_status, content_hash FROM project_files")
            .into_diagnostic()?;

        #[allow(clippy::type_complexity)]
        let file_rows: Vec<(i64, String, Option<String>, Option<String>)> = file_stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .into_diagnostic()?
            .collect::<Result<Vec<_>, _>>()
            .into_diagnostic()?;

        drop(file_stmt);

        // 3. Build lookup maps
        // symbols_by_file: file_id -> per-file symbol rows for extractors / callers
        let mut symbols_by_file: HashMap<i64, Vec<FileSymbolRow>> = HashMap::new();
        let mut resolve_candidates: Vec<ResolveCandidate> = Vec::new();
        // symbol_id -> is_public (edge-cap priority)
        let mut symbol_id_to_public: HashMap<i64, bool> = HashMap::new();

        for (sym_id, file_id, name, kind, is_public, qn, _, span) in &symbol_rows {
            symbols_by_file
                .entry(*file_id)
                .or_default()
                .push(FileSymbolRow {
                    id: *sym_id,
                    name: name.clone(),
                    kind: kind.clone(),
                    is_public: *is_public,
                    qualified_name: qn.clone(),
                    span: *span,
                });
            symbol_id_to_public.insert(*sym_id, *is_public);
            resolve_candidates.push(resolve_candidate_from_row(
                *sym_id,
                *file_id,
                name.clone(),
                qn.clone(),
                kind.clone(),
            ));
        }

        let (candidates_by_bare, candidates_by_qn) = build_resolve_maps(resolve_candidates);

        // file_id -> path and module path (0092)
        let file_paths: HashMap<i64, String> = file_rows
            .iter()
            .map(|(id, path, _, _)| (*id, path.clone()))
            .collect();
        let mut module_path_by_file: HashMap<i64, String> = HashMap::new();
        for (id, path) in &file_paths {
            if let Some(mp) = crate::index::module_path::derive_module_path(path, None) {
                module_path_by_file.insert(*id, mp);
            }
        }
        let bindings_by_file = crate::index::rows::load_all_file_bindings(conn)?;
        let files = file_facts(file_paths.iter().map(|(id, path)| (*id, path.as_str())));

        // No import means a file that is gone, whose row stays: after `x.ts` became
        // `x.tsx`, `./x` is the new one.
        let mut imports = ImportIndex::new(
            &self.repo_path,
            file_rows
                .iter()
                .filter(|(_, _, status, _)| status.as_deref() != Some("DELETED"))
                .map(|(id, path, _, _)| (*id, path.as_str())),
        );

        imports.read_java(symbol_rows.iter().map(|row| (row.0, row.6.as_deref())));
        imports.read_go(symbol_rows.iter().map(|row| (row.0, row.6.as_deref())));
        let rust_facts = RustFacts::new(
            &imports,
            symbol_rows
                .iter()
                .map(|row| (row.0, row.1, row.2.as_str(), row.6.as_deref())),
        );

        let has_symbols = !symbol_rows.is_empty();
        let mut uncovered_code_file = false;

        // 4. Iterate over source files. This can take many seconds, so it runs
        // before the write lock: another writer waits 5 s at most.
        let mut resolved_edges = 0usize;
        let mut unresolved_edges = 0usize;
        let mut ambiguous_edges = 0usize;
        let mut files_processed = 0usize;
        let mut files_skipped = 0usize;
        let mut edges: Vec<EdgeRow> = Vec::new();
        let mut uses: Vec<FileUse> = Vec::new();

        let context = CallContext {
            symbols_by_file,
            symbol_id_to_public,
            candidates_by_bare,
            candidates_by_qn,
            module_path_by_file,
            bindings_by_file,
            files,
            imports,
            rust_facts,
        };
        let repo_path = self.repo_path.as_path();

        map_in_order(
            &file_rows,
            |(file_id, file_path, _, content_hash)| {
                let content = match load_indexed_source(
                    content_cache,
                    file_path,
                    content_hash.as_deref(),
                    repo_path,
                ) {
                    Ok(content) => content,
                    Err(e) => return FileCalls::Unreadable(e),
                };
                if !has_symbols {
                    return FileCalls::NoSymbols;
                }
                match context.file_rows(*file_id, file_path, content.as_ref()) {
                    Ok((file_edges, file_uses)) => FileCalls::Rows(file_edges, file_uses),
                    Err(e) => FileCalls::Failed(e),
                }
            },
            |(_, file_path, parse_status, _), outcome| {
                let (file_edges, file_uses) = match outcome {
                    FileCalls::Rows(file_edges, file_uses) => (file_edges, file_uses),
                    FileCalls::NoSymbols => return Ok(()),
                    FileCalls::Unreadable(e) => {
                        if parse_status.as_deref() != Some("DELETED")
                            && is_supported_code_source_path(&file_path.replace('\\', "/"))
                        {
                            warn!("Call graph: cannot read {file_path}: {e}");
                            uncovered_code_file = true;
                        }
                        if has_symbols {
                            files_skipped += 1;
                        }
                        return Ok(());
                    }
                    FileCalls::Failed(e) => {
                        warn!("Call graph: cannot read the calls of {file_path}: {e}");
                        uncovered_code_file = true;
                        files_skipped += 1;
                        return Ok(());
                    }
                };
                files_processed += 1;

                if file_edges.len() > EDGE_CAP_PER_FILE {
                    warn!(
                        "WARNING: File {} produced {} edges, capping at {} ({} capped)",
                        file_path,
                        file_edges.len(),
                        EDGE_CAP_PER_FILE,
                        file_edges.len() - EDGE_CAP_PER_FILE
                    );
                }

                for edge in &file_edges {
                    match edge.resolution_status.as_str() {
                        "RESOLVED" => resolved_edges += 1,
                        "UNRESOLVED" | "CAPPED" => unresolved_edges += 1,
                        "AMBIGUOUS" => ambiguous_edges += 1,
                        _ => {}
                    }
                }
                edges.extend(file_edges);
                uses.extend(file_uses);
                Ok(())
            },
        )?;
        let total_edges = edges.len();

        #[cfg(test)]
        before_write_lock();
        let read_time = started.elapsed();

        // Native DELETE, all INSERTs and the state share this transaction.
        // Failure before commit rolls back the wipe so leftover natives remain.
        // IMMEDIATE: no writer can commit between the comparison and the commit.
        let tx = rusqlite::Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
            .into_diagnostic()?;
        let locked = Instant::now();
        if state::generation(&tx)? != generation {
            return Ok(None);
        }
        state::clear_built(&tx)?;
        if has_symbols {
            clear_native_structural_edges(&tx)?;
            insert_edges(&tx, &edges)?;
            insert_file_uses(&tx, &uses)?;
        } else {
            info!("No project symbols indexed; skipping call graph.");
        }

        // Without symbols, leftover native edges describe nothing that is indexed.
        let leftover_natives = !has_symbols
            && tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM structural_edges \
                     WHERE IFNULL(evidence, '') NOT LIKE 'scip:%')",
                    [],
                    |row| row.get::<_, bool>(0),
                )
                .into_diagnostic()?;
        if !uncovered_code_file && !leftover_natives {
            state::set_built(&tx)?;
        }
        // Without the wait for the write lock.
        let build_time = read_time + locked.elapsed();
        state::set_build_ms(
            &tx,
            u64::try_from(build_time.as_millis()).unwrap_or(u64::MAX),
        )?;
        tx.commit().into_diagnostic()?;

        info!(
            "Call graph build complete: {} edges ({} resolved, {} ambiguous, {} unresolved) from {} files",
            total_edges, resolved_edges, ambiguous_edges, unresolved_edges, files_processed
        );

        Ok(Some(CallGraphStats {
            total_edges,
            resolved_edges,
            unresolved_edges,
            ambiguous_edges,
            files_processed,
            files_skipped,
        }))
    }
}

/// Helper: parse a symbol_kind string from the DB into a SymbolKind enum.
pub(crate) fn parse_symbol_kind(kind: &str) -> SymbolKind {
    match kind {
        "Function" => SymbolKind::Function,
        "Method" => SymbolKind::Method,
        "Class" => SymbolKind::Class,
        "Struct" => SymbolKind::Struct,
        "Enum" => SymbolKind::Enum,
        "Trait" => SymbolKind::Trait,
        "Interface" => SymbolKind::Interface,
        "Type" => SymbolKind::Type,
        "Variable" => SymbolKind::Variable,
        "Constant" => SymbolKind::Constant,
        "Module" => SymbolKind::Module,
        _ => SymbolKind::Function,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: i64, name: &str, qualified: &str, kind: &str) -> CallerLookupRow {
        CallerLookupRow {
            id,
            symbol_name: name.to_string(),
            qualified_name: qualified.to_string(),
            symbol_kind: kind.to_string(),
            span: None,
        }
    }

    fn by_name(name: &str, rows: &[CallerLookupRow]) -> Option<i64> {
        lookup_caller_id(name, None, &CallerIndex::new(rows), || &[])
    }

    #[test]
    fn spans_give_the_smallest_row_around_a_byte() {
        // Nested, crossing, equal, empty and missing spans, and one id twice.
        let spans = [
            (1, Some((0, 20))),
            (2, Some((2, 8))),
            (3, Some((2, 8))),
            (4, Some((5, 12))),
            (5, Some((12, 12))),
            (6, None),
            (0, Some((14, 18))),
            (0, Some((14, 18))),
            (7, Some((18, 25))),
        ];
        let rows: Vec<CallerLookupRow> = spans
            .iter()
            .enumerate()
            .map(|(i, &(id, span))| CallerLookupRow {
                span,
                ..row(id, &i.to_string(), "", "Function")
            })
            .collect();
        let all: Vec<&CallerLookupRow> = rows.iter().collect();
        let found = Spans::new(&all);
        for at in -1..27 {
            let expected = rows
                .iter()
                .filter_map(|row| row.span.map(|(start, end)| (row, start, end)))
                .filter(|&(_, start, end)| start <= at && at < end)
                .min_by_key(|&(row, start, end)| (end - start, Reverse(row.id)))
                .map(|(row, ..)| &row.symbol_name);
            assert_eq!(
                found.around(at).map(|row| &row.symbol_name),
                expected,
                "{at}"
            );
        }
    }

    #[test]
    fn lookup_caller_id_dotted_inits_do_not_last_win() {
        let symbols = vec![
            row(1, "<init>", "com.example.A.<init>", "Method"),
            row(2, "<init>", "com.example.B.<init>", "Method"),
        ];
        assert_eq!(by_name("com.example.A.<init>", &symbols), Some(1));
        assert_eq!(by_name("com.example.B.<init>", &symbols), Some(2));
        assert_eq!(by_name("com.example.Missing.<init>", &symbols), None);
    }

    #[test]
    fn lookup_caller_id_dotted_requires_callable_kind() {
        let class_only = vec![row(7, "Inner", "com.example.User.Inner", "Class")];
        assert_eq!(by_name("com.example.User.Inner", &class_only), None);
        let both = vec![
            row(7, "Inner", "com.example.User.Inner", "Class"),
            row(8, "Inner", "com.example.User.Inner", "Method"),
        ];
        assert_eq!(by_name("com.example.User.Inner", &both), Some(8));
    }

    #[test]
    fn lookup_caller_id_undotted_last_function_wins() {
        let symbols = vec![
            row(3, "save", "com.example.A.save", "Class"),
            row(4, "save", "com.example.B.save", "Method"),
            row(5, "only", "com.example.Only", "Method"),
            row(6, "save", "save", "Struct"),
            row(7, "Kind", "Kind", "Enum"),
        ];
        assert_eq!(by_name("save", &symbols), Some(4));
        assert_eq!(by_name("only", &symbols), Some(5));
        assert_eq!(by_name("Kind", &symbols), Some(7));
        assert_eq!(by_name("missing", &symbols), None);
    }
}
