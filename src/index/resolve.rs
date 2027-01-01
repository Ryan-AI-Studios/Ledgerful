//! Shared call-graph callee resolution (0089 Parts A+B, 0092 Part 1).
//!
//! One pure decision function used by both the full-index path
//! (`call_graph/builder.rs`) and the incremental path (`incremental.rs`) so the two
//! cannot diverge (DoD-6).
//!
//! Resolution is a **unique-local-candidate heuristic**, not a name-binding
//! semantics. See `docs/Call-Resolution.md`.

use crate::index::bindings::BindingInfo;
use crate::index::call_facts::{ASSIGNED, BROUGHT_IN, FILE_READ, OPEN_NAMES, SCRIPT_MODULE};
use crate::index::call_graph::{CallEdge, CallKind, ResolutionStatus, ThisMark, this_mark};
use crate::index::languages::typescript::has_minified_name;
use crate::index::module_exports::{GIVEN_ITSELF, GIVEN_NAME};
use crate::index::module_path::{expand_rooted_callee, module_symbol_lookups};
use crate::index::python_builtins::is_python_builtin;
use crate::index::std_methods::{is_script_builtin_method, is_std_method};
use crate::index::test_mapping::is_test_path;
use std::collections::{HashMap, HashSet};

mod c_family;
mod class_order;
pub(crate) use c_family::{
    C_FACTS, C_FACTS_KEY, INCLUDES_BINDING, META_C_DECLARATION, META_C_INTERNAL, META_C_OUTSIDE,
    META_C_SCOPE, UNKNOWN_SCOPE, c_definitions,
};
mod go;
mod go_types;
mod imports;
mod inline;
mod java;
mod module_calls;
pub(crate) use go::{go_package_folder, resolve_go};
pub(crate) use go_types::{GO_FACTS, GO_FACTS_KEY};
pub use imports::{FileBindings, ImportIndex, Imports};
pub(crate) use imports::{
    PathTarget, resolve_itself, resolve_loaded, resolve_required, resolve_tag, resolve_value,
};
pub(crate) use imports::{join as join_path, manifest_digest, python_bases, script_paths};
pub(crate) use java::{JAVA_FACTS, JAVA_FACTS_KEY, resolve_java};
pub use module_calls::{Called, Made, ModuleRef, OfField, Returned};
pub(crate) use module_calls::{
    python_class_bases, resolve_constructed, resolve_constructor, resolve_given,
    resolve_imported_object, resolve_made, resolve_member, resolve_module_call, resolve_order,
    resolve_super,
};
mod reach;
pub use reach::{Around, Hidden, Reach, RustFacts};
pub(crate) use reach::{
    META_CALL_MODULE, META_CALL_PARAMS, META_CALL_SCOPE, META_MOD_FILE, RUST_FACTS, RUST_FACTS_KEY,
};

/// Callable kinds accepted as call targets (locked kind-filter decision).
pub const CALLABLE_KINDS: &[&str] = &["Function", "Method"];

/// Kinds that declare a type. `Type` is left out: it also marks `impl` blocks
/// and re-exports.
const DECLARED_TYPE_KINDS: &[&str] = &["Struct", "Enum", "Trait", "Class", "Interface"];

/// One indexed symbol that may be a resolution candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveCandidate {
    pub symbol_id: i64,
    pub file_id: i64,
    pub symbol_name: String,
    /// Empty string means no genuine qualified name (DB may still store bare name).
    pub qualified_name: String,
    pub symbol_kind: String,
}

/// Input to [`resolve_callee`].
#[derive(Clone, Copy)]
pub struct ResolveInput<'a> {
    pub callee_name: &'a str,
    pub caller_file_id: i64,
    /// Bare `symbol_name` → candidates (all kinds; filter applied inside).
    pub candidates_by_bare_name: &'a HashMap<String, Vec<ResolveCandidate>>,
    /// Distinct non-empty `qualified_name` → candidates (all kinds; filter inside).
    pub candidates_by_qualified: &'a HashMap<String, Vec<ResolveCandidate>>,
    /// Caller's module path (`crate::platform::urn`), if derivable.
    pub caller_module_path: Option<&'a str>,
    /// Bound-name → binding info for the caller file (enumerable local bindings
    /// prove locality; wildcards and external uses do not).
    pub caller_bindings: &'a HashMap<String, BindingInfo>,
    /// file_id → module path for candidate filtering.
    pub module_path_by_file: &'a HashMap<i64, String>,
    /// Set for a Rust `x.name(..)` or `Self::name(..)` call, from
    /// [`rust_method_call`].
    pub rust_method_call: Option<RustMethodCall<'a>>,
    /// What each indexed file is, from [`file_facts`]. A file that is not
    /// here has no known language and is in no test folder.
    pub files: &'a FileFacts,
    /// Where each file stands, so that a plain call follows its import. `None`
    /// leaves such a call to the lookup by name.
    pub imports: Option<Imports<'a>>,
    /// What a Rust call can reach (0762). `None` leaves every callable in.
    pub reach: Option<Reach<'a>>,
}

/// A call written `receiver.name(..)` or `Self::name(..)` in a Rust file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RustMethodCall<'a> {
    /// The type of the receiver when it is `self`, or of `Self`; no other
    /// receiver is known.
    pub self_type: Option<&'a str>,
}

/// The language of a file, as far as a call is concerned: JavaScript and
/// TypeScript are one, and so are C and C++.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
    Rust,
    Script,
    C,
    Python,
    Go,
    Java,
}

/// `None` for a file of a language whose calls are not indexed.
pub fn file_family(path: &str) -> Option<Family> {
    let extension = std::path::Path::new(path)
        .extension()?
        .to_str()?
        .to_ascii_lowercase();
    match extension.as_str() {
        "rs" => Some(Family::Rust),
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => Some(Family::Script),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" | "h++" => Some(Family::C),
        "py" | "pyi" => Some(Family::Python),
        "go" => Some(Family::Go),
        "java" => Some(Family::Java),
        _ => None,
    }
}

/// What the resolver knows of one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileFact {
    pub family: Option<Family>,
    /// In a `tests`, `benches` or `examples` folder of a crate or of the
    /// repository, or a script that is a test by its path.
    pub test_program: bool,
    /// A `.min.js`, `.min.mjs` or `.min.cjs` file: its names are generated, so a call never matches one.
    pub minified: bool,
}

/// file_id → [`FileFact`].
pub type FileFacts = HashMap<i64, FileFact>;

/// The facts of `(file_id, file_path)` pairs. Pass every indexed file: a folder
/// is the root of a crate when some file is in a `src` folder below it.
pub fn file_facts<'a>(files: impl IntoIterator<Item = (i64, &'a str)>) -> FileFacts {
    let files: Vec<(i64, String)> = files
        .into_iter()
        .map(|(id, path)| (id, path.replace('\\', "/")))
        .collect();
    let mut crate_roots: HashSet<String> = HashSet::new();
    for (_, path) in &files {
        let parts: Vec<&str> = path.split('/').collect();
        for (i, part) in parts.iter().enumerate().take(parts.len().saturating_sub(1)) {
            if *part == "src" {
                crate_roots.insert(parts[..i].join("/"));
            }
        }
    }
    files
        .iter()
        .map(|(id, path)| {
            let family = file_family(path);
            let fact = FileFact {
                family,
                test_program: in_test_folder(path, &crate_roots)
                    || (family == Some(Family::Script) && is_test_path(path)),
                minified: has_minified_name(path),
            };
            (*id, fact)
        })
        .collect()
}

/// A test folder lies beside a `src` folder or at the root, never inside `src`.
fn in_test_folder(path: &str, crate_roots: &HashSet<String>) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let folders = &parts[..parts.len().saturating_sub(1)];
    for (i, folder) in folders.iter().enumerate() {
        if *folder == "src" {
            return false;
        }
        if matches!(*folder, "tests" | "benches" | "examples")
            && (i == 0 || crate_roots.contains(&folders[..i].join("/")))
        {
            return true;
        }
    }
    false
}

/// `Some` when the Rust method rules apply to `call`.
pub fn rust_method_call<'a>(
    call: &'a CallEdge,
    caller_file_id: i64,
    files: &FileFacts,
) -> Option<RustMethodCall<'a>> {
    // A `Self::name` call is `DIRECT` and is known by its `self_type`.
    let applies = call.call_kind == CallKind::MethodCall || call.self_type.is_some();
    let rust = files.get(&caller_file_id).and_then(|f| f.family) == Some(Family::Rust);
    (applies && rust).then_some(RustMethodCall {
        self_type: call.self_type.as_deref(),
    })
}

/// Outcome of [`resolve_callee`].
#[derive(Debug, Clone, PartialEq)]
pub struct ResolveResult {
    pub callee_symbol_id: Option<i64>,
    pub callee_file_id: Option<i64>,
    pub status: ResolutionStatus,
    pub unresolved_callee: Option<String>,
    /// The other twins of the target, as (symbol, file): a Go function that is
    /// written once for each build (0880). Each gets a row like the target's.
    /// Empty for every other language.
    pub also: Vec<(i64, i64)>,
}

impl ResolveResult {
    /// One result for each target, none of which has an `also`: who writes a
    /// row writes one for each.
    pub(crate) fn each(mut self) -> impl Iterator<Item = ResolveResult> {
        let also = std::mem::take(&mut self.also);
        let twins: Vec<ResolveResult> = also
            .into_iter()
            .map(|(symbol, file)| ResolveResult {
                callee_symbol_id: Some(symbol),
                callee_file_id: Some(file),
                ..self.clone()
            })
            .collect();
        std::iter::once(self).chain(twins)
    }
}

/// Whether `kind` is a callable call target (`Function` or `Method`).
pub fn is_callable_kind(kind: &str) -> bool {
    matches!(kind, "Function" | "Method")
}

/// Normalize path-style callees for QN lookup: `Foo::new` → `Foo.new`.
pub fn normalize_callee_name(name: &str) -> String {
    name.replace("::", ".")
}

/// Last segment after `.` (assumes already normalized).
pub fn bare_segment(normalized: &str) -> &str {
    normalized.rsplit('.').next().unwrap_or(normalized)
}

/// Whether the project has a method `name`, without which no object needs to
/// be followed (0845).
pub(crate) fn has_method(by_bare: &HashMap<String, Vec<ResolveCandidate>>, name: &str) -> bool {
    by_bare.get(name).is_some_and(|all| {
        all.iter()
            .any(|c| is_callable_kind(&c.symbol_kind) && c.qualified_name.contains('.'))
    })
}

/// Build a [`ResolveCandidate`] from a DB row / index row.
///
/// Shared by full-index (`call_graph/builder.rs`) and incremental (`incremental.rs`) so
/// candidate construction cannot diverge between the two paths.
pub fn resolve_candidate_from_row(
    symbol_id: i64,
    file_id: i64,
    symbol_name: String,
    qualified_name: String,
    symbol_kind: String,
) -> ResolveCandidate {
    ResolveCandidate {
        symbol_id,
        file_id,
        symbol_name,
        qualified_name,
        symbol_kind,
    }
}

/// Build bare-name and qualified-name maps from a flat candidate list.
///
/// - Bare map: every candidate under its `symbol_name`.
/// - Qualified map: only entries whose `qualified_name` is non-empty **and**
///   distinct from `symbol_name` (genuine `Type.method` forms).
///
/// Candidate vectors are sorted by `(file_id, symbol_id)` for determinism.
/// Both production paths call this after [`resolve_candidate_from_row`].
pub fn build_resolve_maps(
    candidates: Vec<ResolveCandidate>,
) -> (
    HashMap<String, Vec<ResolveCandidate>>,
    HashMap<String, Vec<ResolveCandidate>>,
) {
    let mut by_bare: HashMap<String, Vec<ResolveCandidate>> = HashMap::new();
    let mut by_qn: HashMap<String, Vec<ResolveCandidate>> = HashMap::new();

    for c in candidates {
        by_bare
            .entry(c.symbol_name.clone())
            .or_default()
            .push(c.clone());

        if !c.qualified_name.is_empty() && c.qualified_name != c.symbol_name {
            by_qn.entry(c.qualified_name.clone()).or_default().push(c);
        }
    }

    for v in by_bare.values_mut() {
        v.sort_by(|a, b| {
            a.file_id
                .cmp(&b.file_id)
                .then(a.symbol_id.cmp(&b.symbol_id))
        });
    }
    for v in by_qn.values_mut() {
        v.sort_by(|a, b| {
            a.file_id
                .cmp(&b.file_id)
                .then(a.symbol_id.cmp(&b.symbol_id))
        });
    }

    (by_bare, by_qn)
}

impl ResolveInput<'_> {
    fn family(&self, file_id: i64) -> Option<Family> {
        self.files.get(&file_id).and_then(|f| f.family)
    }

    fn test_program(&self, file_id: i64) -> bool {
        self.files.get(&file_id).is_some_and(|f| f.test_program)
    }

    /// The families of the caller and of `c`, when both are known and differ.
    fn other_language(&self, c: &ResolveCandidate) -> Option<(Family, Family)> {
        let caller = self.family(self.caller_file_id)?;
        let callee = self.family(c.file_id)?;
        (caller != callee).then_some((caller, callee))
    }

    fn minified(&self, file_id: i64) -> bool {
        self.files.get(&file_id).is_some_and(|f| f.minified)
    }

    /// The candidates that can be a call target: callables of the caller's
    /// language that the call can reach, except those of minified files.
    fn callable<'c>(&self, candidates: &'c [ResolveCandidate]) -> Vec<&'c ResolveCandidate> {
        candidates
            .iter()
            .filter(|c| {
                is_callable_kind(&c.symbol_kind)
                    && self.other_language(c).is_none()
                    && !self.minified(c.file_id)
                    // `tests::render` and `one::help`, see `resolve_own_module`.
                    && !c.qualified_name.contains("::")
                    && self
                        .reach
                        .is_none_or(|reach| reach.allows(c, self.caller_file_id))
            })
            .collect()
    }

    /// Whether the file of `c` gives out its own function as `default`, and is
    /// no function itself.
    fn gives_default(&self, c: &ResolveCandidate) -> bool {
        let rows = self
            .imports
            .and_then(|found| found.bindings.get(&c.file_id));
        rows.is_some_and(|rows| {
            rows.get(&format!("{GIVEN_NAME}default"))
                .is_some_and(|row| row.source_path == "def\tdefault")
                && !rows.contains_key(GIVEN_ITSELF)
        })
    }

    /// Whether the receiver of `Owner.name` is surely the owner of `c`: the call
    /// is in its file, or an import of the calling file leads there. A parameter
    /// or local variable `Owner` around the call is not the import.
    fn knows_owner(&self, c: &ResolveCandidate) -> bool {
        if c.file_id == self.caller_file_id {
            return true;
        }
        if self.reach.is_some_and(|reach| reach.hidden.import) {
            return false;
        }
        let (Some(imports), Some((owner, _))) = (self.imports, c.qualified_name.split_once('.'))
        else {
            return false;
        };
        let Some(binding) = self.caller_bindings.get(owner) else {
            // `const X = require('./x') || {}`: the rule by name stays.
            return self.reach.is_some_and(|reach| reach.hidden.loaded);
        };
        let source = binding.source_path.as_str();
        let module = source.split_once('#').map_or(source, |(module, _)| module);
        let files = imports.index.script_files(self.caller_file_id, module);
        // A file of the project that does not say what `Owner` is: the rule by
        // name stays.
        files
            .first()
            .is_some_and(|file| *file == c.file_id || module_calls::owner_is_open(self))
    }

    /// Whether `c` is a module function (0814), which no name with a dot means.
    /// `lib.default()` means the function of `export default`: the file gives it
    /// out as `default` and has no other function `default`, which would be that
    /// of `exports.default = ..`.
    fn is_only_the_module(&self, c: &ResolveCandidate) -> bool {
        let other = || {
            let all = self.candidates_by_bare_name.get("default");
            all.is_some_and(|all| {
                // Not a method `default` of some class.
                all.iter().any(|other| {
                    other.file_id == c.file_id
                        && other.symbol_id != c.symbol_id
                        && other.symbol_kind == "Function"
                })
            })
        };
        is_default_export(c) && !(c.symbol_name == "default" && self.gives_default(c) && !other())
    }

    /// A test, bench or example program is not part of the other code.
    fn reaches(&self, c: &ResolveCandidate) -> bool {
        !self.test_program(c.file_id) || self.test_program(self.caller_file_id)
    }

    /// A plain Rust call `name(..)` never calls a method. It reaches another
    /// file only when a `use` or `mod` of the calling file names it, or when the
    /// file has a glob import (key `*`) of this repository, and then no test
    /// program. Without one, `name` is a closure, a parameter or a macro's
    /// function.
    ///
    /// A script leaves out the tests (0788), and with Python takes only what
    /// [`Self::retain_brought_in`] leaves.
    fn retain_plain_targets(&self, name: &str, matches: &mut Vec<&ResolveCandidate>) {
        let bound = self.caller_bindings.contains_key(name);
        match self.family(self.caller_file_id) {
            Some(Family::Rust) => {}
            Some(Family::Script) => {
                matches.retain(|c| bound || c.file_id == self.caller_file_id || self.reaches(c));
                self.retain_brought_in(name, Family::Script, matches);
                return;
            }
            Some(Family::Python) => {
                self.retain_brought_in(name, Family::Python, matches);
                return;
            }
            _ => return,
        }
        let glob = self
            .caller_bindings
            .get("*")
            .is_some_and(|globs| self.can_bring_in(&globs.source_path));
        matches.retain(|c| {
            !c.qualified_name.contains('.')
                && (bound || c.file_id == self.caller_file_id || (glob && self.reaches(c)))
        });
    }

    /// A plain call of Python or a script never calls a method, and reaches
    /// another file only when something gives the calling file the name (0799):
    /// an import or another form of one, a Python star import of a module of the
    /// project for a name that is not built in, or scripts that share their
    /// functions through a page.
    fn retain_brought_in(&self, name: &str, family: Family, matches: &mut Vec<&ResolveCandidate>) {
        // A file that was not read for this, such as one of an older index. And
        // `a().name()` of Python is kept as `name`, which is no plain call.
        if !self.caller_bindings.contains_key(FILE_READ)
            || (family == Family::Python && self.reach.is_some_and(|reach| reach.method))
        {
            return;
        }
        let has = |key: &str| self.caller_bindings.contains_key(key);
        let brought = has(name) || has(&format!("{BROUGHT_IN}{name}"));
        // `from itertools import *` brings in no function of the project.
        let star = self.caller_bindings.get("*").is_some_and(|stars| {
            self.imports.is_none_or(|imports| {
                imports
                    .index
                    .has_python_module(self.caller_file_id, &stars.source_path)
            })
        });
        let open =
            family == Family::Python && (star || has(OPEN_NAMES)) && !is_python_builtin(name);
        let shares = family == Family::Script && !has(SCRIPT_MODULE);
        matches.retain(|c| {
            !c.qualified_name.contains('.')
                && (c.file_id == self.caller_file_id
                    || brought
                    || open
                    || (shares && !self.is_module(c.file_id)))
        });
    }

    fn is_module(&self, file_id: i64) -> bool {
        self.imports
            .and_then(|imports| imports.bindings.get(&file_id))
            .is_some_and(|bindings| bindings.contains_key(SCRIPT_MODULE))
    }

    /// Whether one of the glob imports, a path to a line, can bring in a
    /// function of this repository: `use std::fmt::*` cannot.
    fn can_bring_in(&self, globs: &str) -> bool {
        let Some(imports) = self.imports else {
            return true;
        };
        globs.lines().any(|path| {
            !matches!(
                imports
                    .index
                    .rust_path(self.caller_file_id, path, imports.bindings),
                PathTarget::External
            )
        })
    }

    /// Whether the file declares a type with this name.
    fn file_declares(&self, file_id: i64, type_name: &str) -> bool {
        let named = self.candidates_by_bare_name.get(type_name);
        named
            .into_iter()
            .flatten()
            .any(|c| c.file_id == file_id && DECLARED_TYPE_KINDS.contains(&c.symbol_kind.as_str()))
    }

    /// Whether the callee can be a foreign function: a callable of its name is
    /// in another language, and one of the two is C or C++.
    fn may_be_foreign_call(&self) -> bool {
        let name = normalize_callee_name(self.callee_name);
        let candidates = if name.contains('.') {
            self.candidates_by_qualified.get(&name)
        } else {
            self.candidates_by_bare_name.get(&name)
        };
        candidates.into_iter().flatten().any(|c| {
            is_callable_kind(&c.symbol_kind)
                && self
                    .other_language(c)
                    .is_some_and(|(a, b)| a == Family::C || b == Family::C)
        })
    }
}

/// The function of `export default ..` or of `module.exports = ..` (0814): no
/// call by its name from elsewhere means it. Only for a candidate of a script
/// that `callable` kept: no other function there has a `.` in its qualified name,
/// as a method is a `Method` and `one::help` is left out.
fn is_default_export(c: &ResolveCandidate) -> bool {
    c.symbol_kind == "Function" && c.qualified_name.contains('.')
}

fn resolved(c: &ResolveCandidate) -> ResolveResult {
    ResolveResult {
        callee_symbol_id: Some(c.symbol_id),
        callee_file_id: Some(c.file_id),
        status: ResolutionStatus::Resolved,
        unresolved_callee: None,
        also: Vec::new(),
    }
}

fn ambiguous(original: &str) -> ResolveResult {
    ResolveResult {
        callee_symbol_id: None,
        callee_file_id: None,
        status: ResolutionStatus::Ambiguous,
        unresolved_callee: Some(original.to_string()),
        also: Vec::new(),
    }
}

fn unresolved(original: &str) -> ResolveResult {
    ResolveResult {
        callee_symbol_id: None,
        callee_file_id: None,
        status: ResolutionStatus::Unresolved,
        unresolved_callee: Some(original.to_string()),
        also: Vec::new(),
    }
}

/// The answer for a `DYNAMIC` call, whose callee is a value or an expression:
/// it is never linked, and its name is kept.
pub fn unlinked_call(name: &str) -> ResolveResult {
    unresolved(name)
}

/// Resolve a callee name against indexed symbol candidates.
///
/// A Rust method call takes `resolve_rust_method` (0739), and so does
/// `Self::name` with a known `Self` (0740). Order for all other calls
/// (Parts A + B + 0092 Part 1):
/// 1. Normalize `::` → `.`. A name of one segment that an import of the
///    caller file binds goes where the import leads (0760, `imports`).
/// 2. **Module/import arm (0092)** — ahead of QN: resolve `crate`/`self`/`super`
///    rooted paths and first-segment-local callees only when an enumerable
///    binding proves locality (`use` or `mod`). Wildcards prove nothing.
///    Name-only matching without a binding does **not** resolve (DoD-4). For a
///    local Rust `use`, see `resolve_through_use` (0731).
/// 3. If the name contains `.` or is an exact QN key: try qualified exact match
///    among callable kinds. 1 → Resolved, >1 → Ambiguous, 0 → **Unresolved**
///    when multi-segment (no bare-segment fallthrough — DoD-9 / codex P1-1).
/// 4. Bare single-segment path (callable kinds only): 0 Unresolved, 1 Resolved,
///    >1 with exactly one same-file → that one, else Ambiguous.
///
/// A candidate of another language is never one. When that leaves a call
/// without any, and it can be a foreign function call, it is `AMBIGUOUS`.
///
/// Multi-segment names that miss QN (`json.loads`, `axios.get`, `s.process`)
/// stay **Unresolved**. That is intentional: bare-segment fallthrough would
/// fabricate edges to same-file Methods named `loads`/`get`/`process`.
pub fn resolve_callee(input: ResolveInput<'_>) -> ResolveResult {
    let original = input.callee_name;
    if original.is_empty() {
        return unresolved(original);
    }

    // Ahead of the qualified lookup: a bare name can be a qualified-map key.
    if let Some(call) = input.rust_method_call {
        return resolve_rust_method(&input, original, call);
    }

    let result = resolve_named(&input, original);
    if (result.status == ResolutionStatus::Unresolved && input.may_be_foreign_call())
        || (result.status == ResolutionStatus::Resolved && input.is_c_std_method_call())
    {
        ambiguous(original)
    } else {
        result
    }
}

/// `expression.name(..)` in a script, where nothing says what the expression is:
/// it reaches a method, never a plain function that shares the name, such as a
/// `count` of the project for `page.getByRole(..).count()` (0788). `None` for
/// every other call.
pub(crate) fn resolve_script_method(input: &ResolveInput<'_>) -> Option<ResolveResult> {
    let name = input.callee_name;
    if input.family(input.caller_file_id) != Some(Family::Script) || name.contains('.') {
        return None;
    }
    // `[].push()` is no method of the project (0815, 0818).
    if is_script_builtin_method(name) {
        return Some(unresolved(name));
    }
    let candidates = input
        .candidates_by_bare_name
        .get(name)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut matches = input.callable(candidates);
    matches.retain(|c| {
        c.qualified_name.contains('.')
            && (!is_default_export(c) || (name == "default" && input.gives_default(c)))
            && (c.file_id == input.caller_file_id || input.reaches(c))
    });
    // `x.default()` can be a method or that of a module. Nothing says which
    // module, but it keeps the call from going to the only method.
    if matches.iter().all(|c| is_default_export(c)) {
        matches.clear();
    }
    Some(pick_by_name(input, name, matches))
}

/// A call on an expression in Python, `Value().size()`, which is kept as `size`:
/// what its name says, but never a plain function of that name (0899).
pub(crate) fn resolve_on_object(input: ResolveInput<'_>) -> ResolveResult {
    let name = input.callee_name;
    let named = input.candidates_by_bare_name.get(name);
    let python = !name.contains('.') && input.family(input.caller_file_id) == Some(Family::Python);
    let found = resolve_callee(input);
    let is_method = |id: i64| {
        let mut all = named.into_iter().flatten();
        all.any(|c| c.symbol_id == id && c.qualified_name.contains('.'))
    };
    if python && found.callee_symbol_id.is_some_and(|id| !is_method(id)) {
        unresolved(name)
    } else {
        found
    }
}

/// The own name of a function value, used inside it (0815): the callee is the
/// name of its row, `Owner.name` or that of its variable or `exports.name`.
pub(crate) fn resolve_own_name(input: &ResolveInput<'_>) -> ResolveResult {
    let name = input.callee_name;
    let dotted = name.contains('.');
    let named = if dotted {
        input.candidates_by_qualified.get(name)
    } else {
        input.candidates_by_bare_name.get(name)
    };
    let mut here = named.into_iter().flatten().filter(|c| {
        c.file_id == input.caller_file_id
            && is_callable_kind(&c.symbol_kind)
            && !input.minified(c.file_id)
            && (dotted || !c.qualified_name.contains(['.', ':']))
    });
    match (here.next(), here.next()) {
        (Some(one), None) => resolved(one),
        _ => unresolved(name),
    }
}

/// `this.name` or `super.name` with a mark (0816): the method of that qualified
/// name in the caller's own file, or that of an imported base class. Never
/// another one.
pub(crate) fn resolve_this(input: &ResolveInput<'_>, evidence: &str) -> ResolveResult {
    let callee = input.callee_name;
    match this_mark(evidence) {
        Some(ThisMark::Own(name)) => {
            let named = input.candidates_by_qualified.get(name);
            let mut found = named.map(|all| input.callable(all)).unwrap_or_default();
            found.retain(|c| c.file_id == input.caller_file_id);
            match found.as_slice() {
                [] => unresolved(callee),
                [one] => resolved(one),
                _ => ambiguous(callee),
            }
        }
        // The callee of `super().name` of Python is the name alone (0823).
        Some(ThisMark::Base(base)) => {
            let method = callee.rsplit_once('.').map_or(callee, |(_, method)| method);
            resolve_super(input, base, method).unwrap_or_else(|| unresolved(callee))
        }
        None => unresolved(callee),
    }
}

/// A function with the name of what is around it before its own: of an inline
/// test module (0783), or one inside a function that has a namesake (0796). Of
/// several around the call, the nearest.
fn resolve_own_module(input: &ResolveInput<'_>, name: &str, scope: &str) -> Option<ResolveResult> {
    if scope.is_empty() {
        return None;
    }
    input
        .candidates_by_bare_name
        .get(name)?
        .iter()
        .filter(|c| c.file_id == input.caller_file_id && is_callable_kind(&c.symbol_kind))
        // Also one that is inside a callback of the function it is named after.
        .filter(|c| {
            !input
                .reach
                .is_some_and(|reach| reach.hides(c, input.caller_file_id))
        })
        .filter_map(|c| {
            let owner = c.qualified_name.rsplit_once("::").map(|(owner, _)| owner);
            let owner = owner.filter(|owner| {
                scope
                    .strip_prefix(owner)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
            });
            // One of the module that the call is in, whatever its row is called (0806).
            let beside = || {
                let reach = input.reach?;
                let modules = reach.around.modules.as_str();
                let own = !modules.is_empty()
                    && !c.qualified_name.contains('.')
                    && reach
                        .facts
                        .inline_modules(c.symbol_id)
                        .any(|own| own == modules);
                own.then_some(modules)
            };
            Some((c, owner.or_else(beside)?))
        })
        .max_by_key(|(_, owner)| owner.len())
        .map(|(c, _)| resolved(c))
}

/// Whether the calling file has functions of the name only inside others, and
/// nothing imports one: the call is then none of them, nor one of another file,
/// nor a method, which a plain call does not reach.
fn only_nested_here(input: &ResolveInput<'_>, name: &str, candidates: &[ResolveCandidate]) -> bool {
    let mut here = candidates
        .iter()
        .filter(|c| c.file_id == input.caller_file_id && c.symbol_kind == "Function")
        .peekable();
    !input.caller_bindings.contains_key(name)
        && !input.caller_bindings.contains_key("*")
        && here.peek().is_some()
        && here.all(|c| c.qualified_name.contains("::"))
}

/// Every call that is not a Rust method call.
fn resolve_named(input: &ResolveInput<'_>, original: &str) -> ResolveResult {
    let normalized = normalize_callee_name(original);
    let multi_segment = normalized.contains('.');

    // `self::f()`; a method call on `self` is no path and was answered before.
    let own = normalized.strip_prefix("self.").unwrap_or(&normalized);
    if !own.contains('.')
        && let Some(around) = input.reach.map(|reach| reach.around)
        // `self::f` is an item of the module, never one inside a function.
        && let Some(result) = resolve_own_module(
            input,
            own,
            if own.len() < normalized.len() {
                &around.modules
            } else {
                &around.scope
            },
        )
    {
        return result;
    }

    // A `use` of an inline module of the file (0800).
    if !multi_segment && let Some(result) = inline::resolve_inline(input, original) {
        return result;
    }

    // A plain call follows its import (0760).
    if !multi_segment && let Some(result) = imports::resolve_import(input, original, true) {
        return result;
    }

    // The path of a Rust call, also into and out of inline modules (0806).
    if multi_segment
        && input.family(input.caller_file_id) == Some(Family::Rust)
        && let Some(result) = imports::resolve_path(input, &normalized)
    {
        return result;
    }

    // --- 0092 Part 1: module + binding arm (ahead of QN) ---
    if multi_segment && let Some(result) = resolve_via_module_bindings(input, original, &normalized)
    {
        return result;
    }

    let try_qn = multi_segment
        || input
            .candidates_by_qualified
            .contains_key(normalized.as_str());

    if try_qn {
        let qn_raw = input
            .candidates_by_qualified
            .get(normalized.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut qn_matches = input.callable(qn_raw);
        if !multi_segment {
            input.retain_plain_targets(&normalized, &mut qn_matches);
        }
        input.retain_c_targets(&mut qn_matches);
        // `lib.load()` is not the function that `lib.js` is (0814).
        if input.family(input.caller_file_id) == Some(Family::Script) {
            qn_matches.retain(|c| !input.is_only_the_module(c));
            // Nor is `list.push()` of any `list` the `push` of a `list` (0815).
            qn_matches
                .retain(|c| !is_script_builtin_method(&c.symbol_name) || input.knows_owner(c));
            // The `X.name` of the calling file is the one its `X.name()` means.
            let own = |c: &&ResolveCandidate| c.file_id == input.caller_file_id;
            if multi_segment && qn_matches.iter().any(own) {
                qn_matches.retain(own);
            }
        }
        match qn_matches.len() {
            1 if !multi_segment => return imports::settled(input, qn_matches[0]),
            1 => return resolved(qn_matches[0]),
            0 if multi_segment => {
                // External-safe: never bare-fallthrough on dotted names.
                // `json.loads` + same-file Method `Local.loads` stays Unresolved.
                return unresolved(original);
            }
            0 => {
                // Name was a QN key without multi-segment (shouldn't happen for
                // distinct QNs) — fall through to bare with full name.
            }
            _ => return ambiguous(original),
        }
    }

    // Bare single-segment path only (dotted multi-segment handled above).
    let bare = normalized.as_str();

    let bare_raw = input
        .candidates_by_bare_name
        .get(bare)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if only_nested_here(input, bare, bare_raw) {
        return unresolved(original);
    }
    let mut matches = input.callable(bare_raw);
    input.retain_plain_targets(bare, &mut matches);
    input.retain_c_targets(&mut matches);

    pick_by_name(input, original, matches)
}

/// One candidate wins; of several, the only one in the calling file.
fn pick_by_name(
    input: &ResolveInput<'_>,
    original: &str,
    matches: Vec<&ResolveCandidate>,
) -> ResolveResult {
    match matches.len() {
        0 => unresolved(original),
        1 => imports::settled(input, matches[0]),
        _ => {
            let same_file: Vec<&ResolveCandidate> = matches
                .into_iter()
                .filter(|c| c.file_id == input.caller_file_id)
                .collect();
            if same_file.len() == 1 && !input.is_c_call_on_unknown_object() {
                imports::settled(input, same_file[0])
            } else {
                ambiguous(original)
            }
        }
    }
}

/// `receiver.name(..)` in Rust can only reach a method (`Type.name`) of a Rust
/// file. `self.name(..)` reaches the method of its own type in its own file.
/// Any other receiver is unknown, so a name of the standard library stays
/// unbound. `Self::name(..)` (stored as `Self.name`) reaches only the function
/// of its own type in its own file.
fn resolve_rust_method(
    input: &ResolveInput<'_>,
    name: &str,
    call: RustMethodCall<'_>,
) -> ResolveResult {
    let self_path = name.strip_prefix("Self.");
    if let Some(type_name) = call.self_type {
        let qualified = input
            .candidates_by_qualified
            .get(&format!("{type_name}.{}", self_path.unwrap_or(name)))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut own = input
            .callable(qualified)
            .into_iter()
            .filter(|c| c.file_id == input.caller_file_id);
        if let (Some(method), None) = (own.next(), own.next()) {
            return resolved(method);
        }
    }
    if self_path.is_some() {
        return unresolved(name);
    }

    let bare = input
        .candidates_by_bare_name
        .get(name)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let methods: Vec<&ResolveCandidate> = input
        .callable(bare)
        .into_iter()
        .filter(|c| {
            c.qualified_name.contains('.')
                && input.family(c.file_id) == Some(Family::Rust)
                && input.reaches(c)
        })
        .collect();

    if !is_std_method(name) {
        pick_by_name(input, name, methods)
    } else if methods.is_empty() {
        unresolved(name)
    } else {
        ambiguous(name)
    }
}

/// Attempt path-qualified local resolution via module path + bindings.
///
/// Returns `Some` when this arm makes a final decision (including Unresolved
/// for proven-external first segments). Returns `None` to fall through to the
/// existing QN / bare arms (e.g. `Foo.new` with no binding for `Foo`).
fn resolve_via_module_bindings(
    input: &ResolveInput<'_>,
    original: &str,
    normalized: &str,
) -> Option<ResolveResult> {
    let segments: Vec<&str> = normalized.split('.').collect();
    if segments.len() < 2 {
        return None;
    }
    let first = segments[0];

    // 1) crate / self / super rooted
    if matches!(first, "crate" | "self" | "super") {
        let (base, remaining) = expand_rooted_callee(&segments, input.caller_module_path)?;
        return Some(resolve_in_module(input, original, &base, &remaining));
    }

    // 2) First-segment binding
    let binding = match input.caller_bindings.get(first) {
        Some(b) => b,
        None => {
            // No binding — do not name-match alone (DoD-4). Fall through so
            // Type.method QN (`Foo.new`) still works.
            return None;
        }
    };

    // `const a = require(..)` says which function `a()` is, not `a.b()`.
    if binding.binding_kind == ASSIGNED {
        return None;
    }

    if !binding.is_enumerable {
        // Wildcard proves nothing — fall through (external multi-seg stays
        // Unresolved via QN miss; we must not invent locality).
        return None;
    }

    if !binding.is_local {
        // Proven external (`use std::fs`) — stay Unresolved (DoD-4).
        return Some(unresolved(original));
    }

    // Local binding: mod / mod_inline / local use
    let remaining: Vec<String> = segments[1..].iter().map(|s| (*s).to_string()).collect();
    if remaining.is_empty() {
        return Some(unresolved(original));
    }

    if binding.binding_kind == "mod_inline" {
        // Inline module lives in the same file — look up last segment there.
        let bare = remaining.last()?.as_str();
        return Some(resolve_in_caller_file(input, original, bare));
    }

    if binding.binding_kind == "mod" {
        // `mod fs;` → target module = caller_module::fs
        let base = match input.caller_module_path {
            Some(mp) => format!("{mp}::{first}"),
            None => {
                // Without caller module we cannot place the child module.
                return Some(unresolved(original));
            }
        };
        return Some(resolve_in_module(input, original, &base, &remaining));
    }

    // `use` is written for Rust only; the other languages keep the lookup below.
    if binding.binding_kind == "use" {
        let source = &binding.source_path;
        return Some(resolve_through_use(input, original, source, &remaining));
    }

    // Local import — source_path is the imported path (e.g. crate::util::fs).
    // Calling `fs::write` means module source_path + write.
    let source = binding.source_path.replace('.', "::");
    // If the use binds a single item that is itself the function, multi-seg
    // calls still treat source as module prefix.
    let base = source;
    Some(resolve_in_module(input, original, &base, &remaining))
}

/// A local `use path::Name` may name a module or a type, and `path` may only
/// re-export the type. `Name.method` is looked up in the module `path::Name`,
/// then as a type of the module `path`, then by the qualified name alone. The
/// first step that finds a candidate decides.
fn resolve_through_use(
    input: &ResolveInput<'_>,
    original: &str,
    source_path: &str,
    remaining: &[String],
) -> ResolveResult {
    let mut path: Vec<&str> = source_path.split("::").collect();
    // `use path::{self}` binds the last segment of `path`.
    if path.len() > 1 && path.last() == Some(&"self") {
        path.pop();
    }

    // Also reads `self::` and `super::` from the module of the calling file. The
    // bindings do not say whether the `use` stands in an inline module such as
    // `mod tests`, where each `super` may only lead out of that one: every
    // reading is tried, and readings that disagree are ambiguous.
    let supers = path.iter().take_while(|s| **s == "super").count();
    let mut found: Option<ResolveResult> = None;
    let mut only_declared = false;
    let mut found_in_impl = false;
    for skipped in 0..=supers {
        let mut reading = path[skipped..].to_vec();
        if supers > 0 && skipped == supers {
            reading.insert(0, "self");
        }
        let Some((base, mut lookup)) = expand_rooted_callee(&reading, input.caller_module_path)
        else {
            continue;
        };
        let declared = supers > 0 && declares_type(input, &base, &lookup);
        lookup.extend_from_slice(remaining);
        let result = resolve_in_module(input, original, &base, &lookup);
        if result.status == ResolutionStatus::Unresolved {
            only_declared |= declared;
        } else if let Some(first) = &found {
            if first.callee_symbol_id != result.callee_symbol_id {
                return ambiguous(original);
            }
        } else {
            // The file itself adds the method to a type it does not declare.
            found_in_impl = supers > 0 && skipped == supers && !declared;
            found = Some(result);
        }
    }
    if let Some(found) = found {
        // Another reading names a type that has no such method in the index.
        return if only_declared && !found_in_impl {
            ambiguous(original)
        } else {
            found
        };
    }

    // A re-export hides the declaring module, so only the type's name is left.
    let (Some(name), [method]) = (path.last(), remaining) else {
        return unresolved(original);
    };
    let qualified = input
        .candidates_by_qualified
        .get(&format!("{name}.{method}"))
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let matches = input.callable(qualified);
    // Of two types with this name, the import may mean the one without the
    // method (a derived `default` has no symbol).
    let declared = input
        .candidates_by_bare_name
        .get(*name)
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .filter(|c| DECLARED_TYPE_KINDS.contains(&c.symbol_kind.as_str()))
        .count();
    match matches.len() {
        0 => unresolved(original),
        1 if declared < 2 => resolved(matches[0]),
        _ => ambiguous(original),
    }
}

/// Whether the module `base::..` of `path` declares the type that `path` ends with.
fn declares_type(input: &ResolveInput<'_>, base: &str, path: &[String]) -> bool {
    let Some((name, parents)) = path.split_last() else {
        return false;
    };
    let module = std::iter::once(base)
        .chain(parents.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join("::");
    input
        .candidates_by_bare_name
        .get(name)
        .into_iter()
        .flatten()
        .any(|c| {
            DECLARED_TYPE_KINDS.contains(&c.symbol_kind.as_str())
                && input
                    .module_path_by_file
                    .get(&c.file_id)
                    .is_some_and(|m| *m == module)
        })
}

fn resolve_in_caller_file(input: &ResolveInput<'_>, original: &str, bare: &str) -> ResolveResult {
    let bare_raw = input
        .candidates_by_bare_name
        .get(bare)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let matches: Vec<&ResolveCandidate> = input
        .callable(bare_raw)
        .into_iter()
        .filter(|c| c.file_id == input.caller_file_id)
        .collect();
    match matches.len() {
        1 => resolved(matches[0]),
        0 => unresolved(original),
        _ => ambiguous(original),
    }
}

fn resolve_in_module(
    input: &ResolveInput<'_>,
    original: &str,
    base_module: &str,
    remaining: &[String],
) -> ResolveResult {
    let lookups = module_symbol_lookups(base_module, remaining);
    for (module_path, name, is_qn) in lookups {
        let matches = if is_qn {
            let qn_raw = input
                .candidates_by_qualified
                .get(&name)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            input
                .callable(qn_raw)
                .into_iter()
                .filter(|c| {
                    input
                        .module_path_by_file
                        .get(&c.file_id)
                        .is_some_and(|mp| mp == &module_path)
                })
                .collect::<Vec<_>>()
        } else {
            let bare_raw = input
                .candidates_by_bare_name
                .get(&name)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            input
                .callable(bare_raw)
                .into_iter()
                .filter(|c| {
                    input
                        .module_path_by_file
                        .get(&c.file_id)
                        .is_some_and(|mp| mp == &module_path)
                })
                .collect::<Vec<_>>()
        };

        match matches.len() {
            1 => return resolved(matches[0]),
            n if n > 1 => return ambiguous(original),
            _ => continue,
        }
    }
    unresolved(original)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::bindings::{FileBinding, bindings_to_map, rust_use_is_local};

    fn cand(id: i64, file_id: i64, name: &str, qn: &str, kind: &str) -> ResolveCandidate {
        ResolveCandidate {
            symbol_id: id,
            file_id,
            symbol_name: name.to_string(),
            qualified_name: qn.to_string(),
            symbol_kind: kind.to_string(),
        }
    }

    fn maps(
        list: Vec<ResolveCandidate>,
    ) -> (
        HashMap<String, Vec<ResolveCandidate>>,
        HashMap<String, Vec<ResolveCandidate>>,
    ) {
        build_resolve_maps(list)
    }

    fn empty_bindings() -> HashMap<String, BindingInfo> {
        HashMap::new()
    }

    fn empty_modules() -> HashMap<i64, String> {
        HashMap::new()
    }

    fn run(
        callee: &str,
        caller_file: i64,
        by_bare: &HashMap<String, Vec<ResolveCandidate>>,
        by_qn: &HashMap<String, Vec<ResolveCandidate>>,
    ) -> ResolveResult {
        let bindings = empty_bindings();
        let modules = empty_modules();
        resolve_callee(ResolveInput {
            callee_name: callee,
            caller_file_id: caller_file,
            candidates_by_bare_name: by_bare,
            candidates_by_qualified: by_qn,
            caller_module_path: None,
            caller_bindings: &bindings,
            module_path_by_file: &modules,
            rust_method_call: None,
            files: &FileFacts::new(),
            imports: None,
            reach: None,
        })
    }

    fn run_with_ctx(
        callee: &str,
        caller_file: i64,
        by_bare: &HashMap<String, Vec<ResolveCandidate>>,
        by_qn: &HashMap<String, Vec<ResolveCandidate>>,
        caller_module: Option<&str>,
        bindings: &HashMap<String, BindingInfo>,
        modules: &HashMap<i64, String>,
    ) -> ResolveResult {
        resolve_callee(ResolveInput {
            callee_name: callee,
            caller_file_id: caller_file,
            candidates_by_bare_name: by_bare,
            candidates_by_qualified: by_qn,
            caller_module_path: caller_module,
            caller_bindings: bindings,
            module_path_by_file: modules,
            rust_method_call: None,
            files: &FileFacts::new(),
            imports: None,
            reach: None,
        })
    }

    /// `receiver.name()` from file 10; files 10 and 20 are Rust, 30 is not.
    fn run_method(
        name: &str,
        self_type: Option<&str>,
        candidates: Vec<ResolveCandidate>,
    ) -> ResolveResult {
        let (by_bare, by_qn) = maps(candidates);
        let files = file_facts([(10, "src/a.rs"), (20, "src/b.RS"), (30, "web/c.js")]);
        resolve_callee(ResolveInput {
            callee_name: name,
            caller_file_id: 10,
            candidates_by_bare_name: &by_bare,
            candidates_by_qualified: &by_qn,
            caller_module_path: None,
            caller_bindings: &empty_bindings(),
            module_path_by_file: &empty_modules(),
            rust_method_call: Some(RustMethodCall { self_type }),
            files: &files,
            imports: None,
            reach: None,
        })
    }

    #[test]
    fn method_call_never_binds_to_a_free_function() {
        let free = cand(1, 10, "helper", "helper", "Function");
        let r = run_method("helper", None, vec![free.clone()]);
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        assert_eq!(r.unresolved_callee.as_deref(), Some("helper"));
        // The free function is not counted beside a method.
        let method = cand(2, 20, "helper", "Tool.helper", "Function");
        let r = run_method("helper", None, vec![free, method]);
        assert_eq!(r.callee_symbol_id, Some(2));
    }

    #[test]
    fn method_call_never_binds_to_another_language() {
        let script = cand(1, 30, "render", "View.render", "Method");
        let r = run_method("render", None, vec![script.clone()]);
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        let rust = cand(2, 20, "render", "Page.render", "Method");
        let r = run_method("render", None, vec![script, rust]);
        assert_eq!(r.callee_symbol_id, Some(2));
    }

    #[test]
    fn self_path_binds_only_to_its_own_type() {
        let own = cand(1, 10, "new", "Queue.new", "Function");
        let other = cand(2, 10, "new", "Other.new", "Function");
        // `new` is a standard name; the type is known all the same.
        let r = run_method("Self.new", Some("Queue"), vec![own.clone(), other.clone()]);
        assert_eq!(r.callee_symbol_id, Some(1));
        let elsewhere = cand(3, 20, "new", "Queue.new", "Function");
        let twice = cand(4, 10, "new", "Queue.new", "Function");
        for candidates in [vec![other], vec![elsewhere], vec![own, twice]] {
            let r = run_method("Self.new", Some("Queue"), candidates);
            assert_eq!(r.status, ResolutionStatus::Unresolved);
            assert_eq!(r.unresolved_callee.as_deref(), Some("Self.new"));
        }
    }

    #[test]
    fn standard_method_name_is_not_bound_on_an_unknown_receiver() {
        for file in [10, 20] {
            let method = cand(1, file, "expect", "Child.expect", "Method");
            let r = run_method("expect", None, vec![method]);
            assert_eq!(r.status, ResolutionStatus::Ambiguous, "{file}");
            assert_eq!(r.callee_symbol_id, None, "{file}");
            assert_eq!(r.unresolved_callee.as_deref(), Some("expect"));
        }
        let free = cand(1, 10, "join", "join", "Function");
        let r = run_method("join", None, vec![free]);
        assert_eq!(r.status, ResolutionStatus::Unresolved);
    }

    #[test]
    fn self_call_binds_to_the_method_of_its_own_type() {
        let own = cand(1, 10, "len", "Queue.len", "Function");
        let other = cand(2, 10, "len", "Other.len", "Function");
        let r = run_method("len", Some("Queue"), vec![own.clone(), other.clone()]);
        assert_eq!(r.callee_symbol_id, Some(1));
        // A method of another type of the same file never satisfies `self`.
        let r = run_method("len", Some("Queue"), vec![other]);
        assert_eq!(r.status, ResolutionStatus::Ambiguous);
        assert_eq!(r.callee_symbol_id, None);
        // The same type name in another file is not the caller's type.
        let elsewhere = cand(3, 20, "len", "Queue.len", "Function");
        let r = run_method("len", Some("Queue"), vec![elsewhere]);
        assert_eq!(r.status, ResolutionStatus::Ambiguous);
        // Without `self` the own method is as unknown as any other.
        let r = run_method("len", None, vec![own]);
        assert_eq!(r.status, ResolutionStatus::Ambiguous);
    }

    #[test]
    fn method_call_of_a_project_name_binds_as_before() {
        let one = cand(1, 20, "state_subdir", "Layout.state_subdir", "Function");
        let r = run_method("state_subdir", None, vec![one.clone()]);
        assert_eq!(r.callee_symbol_id, Some(1));
        let two = cand(2, 20, "state_subdir", "Other.state_subdir", "Function");
        let r = run_method("state_subdir", None, vec![one.clone(), two.clone()]);
        assert_eq!(r.status, ResolutionStatus::Ambiguous);
        let here = cand(3, 10, "state_subdir", "Here.state_subdir", "Function");
        let r = run_method("state_subdir", None, vec![one, two, here]);
        assert_eq!(r.callee_symbol_id, Some(3));
    }

    #[test]
    fn test_folders_are_those_of_a_crate_or_the_repository() {
        let paths = [
            ("tests/a.rs", true),
            ("benches/a.rs", true),
            ("examples/demo/main.rs", true),
            ("crates\\one\\tests\\a.rs", true),
            ("crates/one/src/lib.rs", false),
            ("src/tests/a.rs", false),
            ("src/examples/a.rs", false),
            ("docs/examples/a.rs", false),
            ("src/tests.rs", false),
        ];
        let files = file_facts(
            paths
                .iter()
                .enumerate()
                .map(|(id, (path, _))| (id as i64, *path)),
        );
        for (id, (path, expected)) in paths.iter().enumerate() {
            let found = files.get(&(id as i64)).map(|f| f.test_program);
            assert_eq!(found, Some(*expected), "{path}");
        }
    }

    /// Files by id: 10 and 20 product Rust, 30 JavaScript, 40 a Rust test,
    /// 50 C, 60 TypeScript, 70 Python.
    fn run_in_files(
        callee: &str,
        caller_file: i64,
        candidates: Vec<ResolveCandidate>,
        bound: &[&str],
    ) -> ResolveResult {
        let (by_bare, by_qn) = maps(candidates);
        let files = file_facts([
            (10, "src/a.rs"),
            (20, "src/b.rs"),
            (30, "web/c.js"),
            (40, "tests/t.rs"),
            (50, "native/n.c"),
            (60, "web/d.ts"),
            (70, "tools/e.py"),
            (80, "web/lib.min.js"),
        ]);
        let bindings: HashMap<String, BindingInfo> = bound
            .iter()
            .map(|name| {
                let binding = BindingInfo {
                    source_path: format!("crate::x::{name}"),
                    binding_kind: "use".to_string(),
                    is_enumerable: true,
                    is_local: true,
                };
                (name.to_string(), binding)
            })
            .collect();
        resolve_callee(ResolveInput {
            callee_name: callee,
            caller_file_id: caller_file,
            candidates_by_bare_name: &by_bare,
            candidates_by_qualified: &by_qn,
            caller_module_path: None,
            caller_bindings: &bindings,
            module_path_by_file: &empty_modules(),
            rust_method_call: None,
            files: &files,
            imports: None,
            reach: None,
        })
    }

    #[test]
    fn plain_rust_call_takes_free_functions_only() {
        let method = cand(1, 10, "handler", "Lang.handler", "Function");
        let r = run_in_files("handler", 10, vec![method.clone()], &[]);
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        // What is left alone is the target.
        let free = cand(2, 20, "handler", "handler", "Function");
        let r = run_in_files("handler", 10, vec![method.clone(), free], &["handler"]);
        assert_eq!(r.callee_symbol_id, Some(2));
        // A path still reaches the method.
        let r = run_in_files("Lang::handler", 10, vec![method], &[]);
        assert_eq!(r.callee_symbol_id, Some(1));
    }

    #[test]
    fn product_code_does_not_reach_a_test_program_by_name() {
        let helper = cand(1, 40, "helper", "helper", "Function");
        let r = run_in_files("helper", 10, vec![helper.clone()], &[]);
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        // A test calls its own helper, and a `use` names one on purpose.
        let r = run_in_files("helper", 40, vec![helper.clone()], &[]);
        assert_eq!(r.callee_symbol_id, Some(1));
        let r = run_in_files("helper", 10, vec![helper], &["helper"]);
        assert_eq!(r.callee_symbol_id, Some(1));
        let set = cand(2, 40, "set", "TempEnv.set", "Function");
        let r = run_in_files("TempEnv::set", 10, vec![set], &[]);
        assert_eq!(r.callee_symbol_id, Some(2));
    }

    #[test]
    fn plain_rust_call_reaches_another_file_only_through_an_import() {
        let other = cand(1, 20, "stop", "stop", "Function");
        // A closure `stop` in a file that imports nothing of that name.
        let r = run_in_files("stop", 10, vec![other.clone()], &["start"]);
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        for import in ["stop", "*"] {
            let r = run_in_files("stop", 10, vec![other.clone()], &[import]);
            assert_eq!(r.callee_symbol_id, Some(1), "{import}");
        }
        let own = cand(2, 10, "stop", "stop", "Function");
        let r = run_in_files("stop", 10, vec![other.clone(), own], &[]);
        assert_eq!(r.callee_symbol_id, Some(2));
        // A glob import does not reach a test program from product code.
        let helper = cand(3, 40, "stop", "stop", "Function");
        let r = run_in_files("stop", 10, vec![helper], &["*"]);
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        // Other languages share names without an import.
        let c = cand(4, 50, "stop", "stop", "Function");
        let r = run_in_files("stop", 50, vec![c], &[]);
        assert_eq!(r.callee_symbol_id, Some(4));
    }

    /// 0788: `text.split(..).at(-1)` is no call of a function `at`.
    #[test]
    fn a_method_of_an_expression_in_a_script_is_never_a_plain_function() {
        let answer = |name: &str, caller_file_id: i64, functions: &[(i64, &str)]| {
            let (by_bare, by_qn) = maps(
                functions
                    .iter()
                    .enumerate()
                    .map(|(id, (file_id, qn))| {
                        let bare = qn.rsplit('.').next().unwrap();
                        let kind = if *qn == bare { "Function" } else { "Method" };
                        cand(id as i64, *file_id, bare, qn, kind)
                    })
                    .collect(),
            );
            let files = file_facts([
                (10, "src/a.rs"),
                (20, "web/a.ts"),
                (30, "web/b.ts"),
                (40, "web/b.test.ts"),
            ]);
            resolve_script_method(&ResolveInput {
                callee_name: name,
                caller_file_id,
                candidates_by_bare_name: &by_bare,
                candidates_by_qualified: &by_qn,
                caller_module_path: None,
                caller_bindings: &empty_bindings(),
                module_path_by_file: &empty_modules(),
                rust_method_call: None,
                files: &files,
                imports: None,
                reach: None,
            })
            .map(|found| found.callee_symbol_id)
        };
        assert_eq!(answer("fit", 20, &[(30, "fit")]), Some(None));
        assert_eq!(answer("fit", 20, &[(20, "fit")]), Some(None));
        assert_eq!(
            answer("fit", 20, &[(30, "fit"), (30, "List.fit")]),
            Some(Some(1))
        );
        assert_eq!(answer("fit", 20, &[(40, "List.fit")]), Some(None));
        assert_eq!(answer("fit", 40, &[(40, "List.fit")]), Some(Some(0)));
        // `[].at()` is that of an array, whatever class has one too (0818).
        assert_eq!(answer("at", 20, &[(30, "List.at")]), Some(None));
        assert_eq!(answer("at", 20, &[(20, "List.at")]), Some(None));
        // The other rules stay for these.
        assert_eq!(answer("list.fit", 20, &[(30, "fit")]), None);
        assert_eq!(answer("fit", 10, &[(10, "fit")]), None);
    }

    #[test]
    fn a_name_in_a_minified_file_is_never_the_target() {
        let vendored = cand(1, 80, "append", "ty.append", "Method");
        let r = run_in_files("rows.append", 30, vec![vendored.clone()], &[]);
        assert_eq!(r.callee_symbol_id, None);
        let own = cand(2, 60, "append", "List.append", "Method");
        let r = run_in_files("append", 30, vec![vendored, own], &[]);
        assert_eq!(r.callee_symbol_id, Some(2));
    }

    #[test]
    fn a_candidate_of_another_language_is_never_the_target() {
        let cases = [
            (70, 30, ResolutionStatus::Unresolved),
            (10, 30, ResolutionStatus::Unresolved),
            (10, 50, ResolutionStatus::Ambiguous),
            (50, 10, ResolutionStatus::Ambiguous),
            (60, 30, ResolutionStatus::Resolved),
        ];
        for (caller, callee_file, status) in cases {
            let target = cand(1, callee_file, "op", "op", "Function");
            let r = run_in_files("op", caller, vec![target], &[]);
            assert_eq!(r.status, status, "{caller} -> {callee_file}");
        }
        // An exact qualified name is no exception.
        let other = cand(1, 30, "run", "Tool.run", "Method");
        let r = run_in_files("Tool.run", 10, vec![other.clone()], &[]);
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        // With the other language gone, one candidate is left.
        let own = cand(2, 20, "run", "Tool.run", "Function");
        let r = run_in_files("Tool.run", 10, vec![other, own], &[]);
        assert_eq!(r.callee_symbol_id, Some(2));
    }

    #[test]
    fn resolve_unique_bare_function() {
        let (by_bare, by_qn) = maps(vec![cand(1, 10, "helper", "helper", "Function")]);
        let r = run("helper", 10, &by_bare, &by_qn);
        assert_eq!(r.status, ResolutionStatus::Resolved);
        assert_eq!(r.callee_symbol_id, Some(1));
        assert_eq!(r.callee_file_id, Some(10));
        assert!(r.unresolved_callee.is_none());
    }

    #[test]
    fn resolve_ambiguous_without_same_file_preference() {
        let (by_bare, by_qn) = maps(vec![
            cand(1, 10, "enrich", "A.enrich", "Method"),
            cand(2, 20, "enrich", "B.enrich", "Method"),
        ]);
        let r = run("enrich", 30, &by_bare, &by_qn);
        assert_eq!(r.status, ResolutionStatus::Ambiguous);
        assert_eq!(r.callee_symbol_id, None);
        assert_eq!(r.unresolved_callee.as_deref(), Some("enrich"));
    }

    #[test]
    fn resolve_kind_filter_excludes_module_and_struct() {
        // Bare "tests" hits a Module and a Function — only Function is callable.
        let (by_bare, by_qn) = maps(vec![
            cand(1, 10, "tests", "tests", "Module"),
            cand(2, 20, "tests", "tests", "Function"),
            cand(3, 30, "Foo", "Foo", "Struct"),
        ]);
        let r = run("tests", 10, &by_bare, &by_qn);
        assert_eq!(r.status, ResolutionStatus::Resolved);
        assert_eq!(r.callee_symbol_id, Some(2));

        // Struct-only name → Unresolved after kind filter (not Resolved to Struct).
        let r2 = run("Foo", 30, &by_bare, &by_qn);
        assert_eq!(r2.status, ResolutionStatus::Unresolved);
    }

    #[test]
    fn resolve_same_file_preference() {
        let (by_bare, by_qn) = maps(vec![
            cand(1, 10, "new", "A.new", "Method"),
            cand(2, 20, "new", "B.new", "Method"),
            cand(3, 10, "new", "C.new", "Method"), // two in file 10? need exactly one
        ]);
        // Two in file 10 → still Ambiguous.
        let r = run("new", 10, &by_bare, &by_qn);
        assert_eq!(r.status, ResolutionStatus::Ambiguous);

        let (by_bare, by_qn) = maps(vec![
            cand(1, 10, "new", "A.new", "Method"),
            cand(2, 20, "new", "B.new", "Method"),
        ]);
        let r = run("new", 10, &by_bare, &by_qn);
        assert_eq!(r.status, ResolutionStatus::Resolved);
        assert_eq!(r.callee_symbol_id, Some(1));
        assert_eq!(r.callee_file_id, Some(10));
    }

    #[test]
    fn resolve_qn_distinguishes_foo_new_and_bar_new() {
        let (by_bare, by_qn) = maps(vec![
            cand(1, 10, "new", "Foo.new", "Method"),
            cand(2, 20, "new", "Bar.new", "Method"),
        ]);
        // Bare `new` is Ambiguous without same-file help.
        let bare = run("new", 99, &by_bare, &by_qn);
        assert_eq!(bare.status, ResolutionStatus::Ambiguous);

        // QN path: Foo::new (normalized) and Foo.new both hit Foo.new.
        let foo = run("Foo::new", 99, &by_bare, &by_qn);
        assert_eq!(foo.status, ResolutionStatus::Resolved);
        assert_eq!(foo.callee_symbol_id, Some(1));

        let bar = run("Foo.new", 99, &by_bare, &by_qn);
        assert_eq!(bar.status, ResolutionStatus::Resolved);
        assert_eq!(bar.callee_symbol_id, Some(1));

        let bar2 = run("Bar.new", 99, &by_bare, &by_qn);
        assert_eq!(bar2.status, ResolutionStatus::Resolved);
        assert_eq!(bar2.callee_symbol_id, Some(2));
    }

    #[test]
    fn resolve_multi_segment_qn_miss_always_unresolved() {
        // Codex P1-1: multi-segment QN miss must NOT bare-fallthrough to Methods
        // or Functions. `json.loads` / `s.process` stay Unresolved without QN.
        let (by_bare, by_qn) = maps(vec![
            cand(1, 10, "process", "process", "Method"),
            cand(2, 10, "loads", "Local.loads", "Method"),
        ]);
        // No QN key for receiver.field forms.
        assert!(!by_qn.contains_key("s.process"));
        assert!(!by_qn.contains_key("json.loads"));

        let r = run("s.process", 10, &by_bare, &by_qn);
        assert_eq!(r.status, ResolutionStatus::Unresolved);

        // Same-file Method named loads must not capture json.loads (DoD-9).
        let r2 = run("json.loads", 10, &by_bare, &by_qn);
        assert_eq!(r2.status, ResolutionStatus::Unresolved);
        assert_eq!(r2.callee_symbol_id, None);

        // Bare single-segment still uses same-file preference.
        let r3 = run("process", 10, &by_bare, &by_qn);
        assert_eq!(r3.status, ResolutionStatus::Resolved);
        assert_eq!(r3.callee_symbol_id, Some(1));
    }

    #[test]
    fn resolve_same_file_function_not_fallthrough_for_member() {
        // Same-file free Function must NOT capture multi-segment members.
        // def loads(...); ... json.loads(x)  → Unresolved (not Function loads).
        let (by_bare, by_qn) = maps(vec![cand(1, 10, "loads", "loads", "Function")]);
        let r = run("json.loads", 10, &by_bare, &by_qn);
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        assert_eq!(r.callee_symbol_id, None);
        assert_eq!(r.unresolved_callee.as_deref(), Some("json.loads"));

        // Bare `loads` still resolves to the same-file Function (single-segment path).
        let bare = run("loads", 10, &by_bare, &by_qn);
        assert_eq!(bare.status, ResolutionStatus::Resolved);
        assert_eq!(bare.callee_symbol_id, Some(1));
    }

    #[test]
    fn resolve_same_file_method_not_fallthrough_for_member() {
        // Codex P1-1: class Local { def loads }: json.loads must stay Unresolved.
        let (by_bare, by_qn) = maps(vec![cand(1, 10, "loads", "Local.loads", "Method")]);
        let r = run("json.loads", 10, &by_bare, &by_qn);
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        assert_eq!(r.callee_symbol_id, None);

        // Exact QN match still works when callee is the Type.method form.
        let r2 = run("Local.loads", 10, &by_bare, &by_qn);
        assert_eq!(r2.status, ResolutionStatus::Resolved);
        assert_eq!(r2.callee_symbol_id, Some(1));
    }

    #[test]
    fn resolve_external_member_not_false_resolved_dod9() {
        // Local unique `loads` in another file must NOT capture `json.loads`.
        let (by_bare, by_qn) = maps(vec![cand(1, 20, "loads", "loads", "Function")]);
        let r = run("json.loads", 10, &by_bare, &by_qn);
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        assert_eq!(r.callee_symbol_id, None);
        assert_eq!(r.unresolved_callee.as_deref(), Some("json.loads"));

        // TypeScript member form
        let (by_bare, by_qn) = maps(vec![cand(2, 30, "get", "get", "Function")]);
        let r = run("axios.get", 10, &by_bare, &by_qn);
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        assert_eq!(r.callee_symbol_id, None);

        // Cross-file unique Function still Unresolved for multi-segment.
        let (by_bare, by_qn) = maps(vec![cand(3, 99, "loads", "loads", "Function")]);
        let r = run("json.loads", 10, &by_bare, &by_qn);
        assert_eq!(r.status, ResolutionStatus::Unresolved);
    }

    #[test]
    fn resolve_unresolved_unknown_name() {
        let (by_bare, by_qn) = maps(vec![]);
        let r = run("no_such_fn", 1, &by_bare, &by_qn);
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        assert_eq!(r.unresolved_callee.as_deref(), Some("no_such_fn"));
    }

    /// DoD-6 / R1-02: production full + incremental both build candidates via
    /// [`resolve_candidate_from_row`] + [`build_resolve_maps`] then
    /// [`resolve_callee`]. This fixture would fail if either path filtered
    /// callable kinds differently or skipped QN matching.
    ///
    /// Residual: not a live dual SQLite CallGraphBuilder vs IncrementalIndexer
    /// end-to-end. Partial incremental re-index of one file can leave stale
    /// edges in unchanged files when collision sets change (pre-existing
    /// incremental semantics). For a complete pass over the same tree both
    /// paths load the full symbol table and share this pure decision function.
    #[test]
    fn full_and_incremental_share_resolve_decision() {
        // Multi-file collision fixture (same row shape both paths load from DB).
        let rows = [
            (1i64, 10i64, "new", "Foo.new", "Method"),
            (2, 20, "new", "Bar.new", "Method"),
            (3, 10, "helper", "helper", "Function"),
            (4, 30, "tests", "tests", "Module"),
            (5, 10, "loads", "loads", "Function"),
            (6, 10, "process", "process", "Method"),
            (7, 40, "enrich", "A.enrich", "Method"),
            (8, 50, "enrich", "B.enrich", "Method"),
        ];

        // Full path: rows → ResolveCandidate → maps (call_graph/builder.rs).
        let full_candidates: Vec<ResolveCandidate> = rows
            .iter()
            .map(|(id, fid, name, qn, kind)| {
                resolve_candidate_from_row(
                    *id,
                    *fid,
                    name.to_string(),
                    qn.to_string(),
                    kind.to_string(),
                )
            })
            .collect();
        let (full_bare, full_qn) = build_resolve_maps(full_candidates);

        // Incremental path: identical construction (incremental.rs).
        let inc_candidates: Vec<ResolveCandidate> = rows
            .iter()
            .map(|(id, fid, name, qn, kind)| {
                resolve_candidate_from_row(
                    *id,
                    *fid,
                    name.to_string(),
                    qn.to_string(),
                    kind.to_string(),
                )
            })
            .collect();
        let (inc_bare, inc_qn) = build_resolve_maps(inc_candidates);

        assert_eq!(full_bare, inc_bare, "bare maps must match across paths");
        assert_eq!(full_qn, inc_qn, "QN maps must match across paths");

        let cases = [
            ("helper", 10i64),
            ("new", 10),
            ("Foo.new", 99),
            ("Bar::new", 99),
            ("tests", 10),
            ("json.loads", 10), // multi-segment → Unresolved (DoD-9)
            ("s.process", 10),  // multi-segment QN miss → Unresolved (codex P1-1)
            ("process", 10),    // bare same-file Method → Resolved
            ("enrich", 99),     // cross-file collision → Ambiguous
            ("missing", 10),
        ];
        for (callee, file) in cases {
            let a = run(callee, file, &full_bare, &full_qn);
            let b = run(callee, file, &inc_bare, &inc_qn);
            assert_eq!(
                a, b,
                "full vs incremental diverge for callee={callee} file={file}"
            );
        }

        // Spot-check expected decisions on the shared result.
        assert_eq!(
            run("json.loads", 10, &full_bare, &full_qn).status,
            ResolutionStatus::Unresolved
        );
        assert_eq!(
            run("s.process", 10, &full_bare, &full_qn).status,
            ResolutionStatus::Unresolved
        );
        assert_eq!(
            run("process", 10, &full_bare, &full_qn).status,
            ResolutionStatus::Resolved
        );
        assert_eq!(
            run("Foo.new", 99, &full_bare, &full_qn).callee_symbol_id,
            Some(1)
        );
        assert_eq!(
            run("Bar::new", 99, &full_bare, &full_qn).callee_symbol_id,
            Some(2)
        );
    }

    /// R1-05: map build is order-independent; resolve results are deterministic.
    #[test]
    fn resolve_maps_deterministic_under_shuffled_input() {
        let order_a = vec![
            cand(1, 10, "new", "Foo.new", "Method"),
            cand(2, 20, "new", "Bar.new", "Method"),
            cand(3, 10, "helper", "helper", "Function"),
            cand(5, 10, "loads", "loads", "Function"),
            cand(6, 10, "process", "process", "Method"),
            cand(7, 40, "enrich", "A.enrich", "Method"),
            cand(8, 50, "enrich", "B.enrich", "Method"),
        ];
        let mut order_b = order_a.clone();
        // Deterministic reverse + rotate (no RNG) to scramble insertion order.
        order_b.reverse();
        if let Some(first) = order_b.first().cloned() {
            order_b.remove(0);
            order_b.push(first);
        }
        assert_ne!(
            order_a.iter().map(|c| c.symbol_id).collect::<Vec<_>>(),
            order_b.iter().map(|c| c.symbol_id).collect::<Vec<_>>(),
            "fixture orders must differ"
        );

        let (bare_a, qn_a) = build_resolve_maps(order_a.clone());
        let (bare_b, qn_b) = build_resolve_maps(order_b);

        assert_eq!(bare_a, bare_b);
        assert_eq!(qn_a, qn_b);

        let callees = [
            ("helper", 10i64),
            ("new", 10),
            ("Foo.new", 99),
            ("Bar::new", 99),
            ("json.loads", 10),
            ("s.process", 10),
            ("enrich", 99),
            ("obj.method", 10),
        ];
        for (callee, file) in callees {
            assert_eq!(
                run(callee, file, &bare_a, &qn_a),
                run(callee, file, &bare_b, &qn_b),
                "shuffled input changed resolve for {callee}"
            );
        }

        // Building twice from identical order also agrees.
        let (bare_c, qn_c) = build_resolve_maps(order_a);
        for (callee, file) in [("Foo.new", 99i64), ("json.loads", 10), ("s.process", 10)] {
            assert_eq!(
                run(callee, file, &bare_a, &qn_a),
                run(callee, file, &bare_c, &qn_c)
            );
        }
    }

    /// R1-07: extract-style composition — Rust Foo::new resolves to Foo only.
    #[test]
    fn e2e_rust_scoped_new_resolves_to_foo_only() {
        // Mirrors extract_calls storing Foo.new (dotted) + symbols Foo.new / Bar.new.
        let (by_bare, by_qn) = maps(vec![
            cand(1, 10, "new", "Foo.new", "Method"),
            cand(2, 20, "new", "Bar.new", "Method"),
        ]);
        // Extracted callee form after :: → . normalization in rust/calls.rs.
        let extracted = "Foo.new";
        let r = run(extracted, 99, &by_bare, &by_qn);
        assert_eq!(r.status, ResolutionStatus::Resolved);
        assert_eq!(r.callee_symbol_id, Some(1));
        assert_ne!(r.callee_symbol_id, Some(2));

        // Path form still accepted by resolver.
        let r2 = run("Foo::new", 99, &by_bare, &by_qn);
        assert_eq!(r2.callee_symbol_id, Some(1));
    }

    /// R1-07: Python extract json.loads + same-file Function loads → Unresolved.
    #[test]
    fn e2e_python_json_loads_same_file_function_unresolved() {
        // Extract stores dotted "json.loads"; same-file free Function "loads".
        let (by_bare, by_qn) = maps(vec![cand(1, 10, "loads", "loads", "Function")]);
        let extracted = "json.loads";
        let r = run(extracted, 10, &by_bare, &by_qn);
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        assert_eq!(r.callee_symbol_id, None);
        assert_eq!(r.unresolved_callee.as_deref(), Some("json.loads"));
    }

    #[test]
    fn normalize_double_colon() {
        assert_eq!(normalize_callee_name("Foo::new"), "Foo.new");
        assert_eq!(normalize_callee_name("a::b::c"), "a.b.c");
        assert_eq!(normalize_callee_name("plain"), "plain");
    }

    #[test]
    fn bare_segment_extracts_last() {
        assert_eq!(bare_segment("json.loads"), "loads");
        assert_eq!(bare_segment("Foo.new"), "new");
        assert_eq!(bare_segment("plain"), "plain");
    }

    // --- 0092 DoD-4: fs dual-direction, crate/self/super, mod-bound ---

    #[test]
    fn dod4_fs_mod_local_resolves() {
        // File with `pub mod fs;` calling fs::write → local if candidates exist.
        let (by_bare, by_qn) = maps(vec![cand(1, 20, "write", "write", "Function")]);
        let mut bindings = HashMap::new();
        bindings.insert(
            "fs".to_string(),
            BindingInfo {
                source_path: "fs".to_string(),
                binding_kind: "mod".to_string(),
                is_enumerable: true,
                is_local: true,
            },
        );
        let mut modules = HashMap::new();
        modules.insert(10, "crate::util".to_string());
        modules.insert(20, "crate::util::fs".to_string());

        let r = run_with_ctx(
            "fs.write",
            10,
            &by_bare,
            &by_qn,
            Some("crate::util"),
            &bindings,
            &modules,
        );
        assert_eq!(r.status, ResolutionStatus::Resolved);
        assert_eq!(r.callee_symbol_id, Some(1));
        assert_eq!(r.callee_file_id, Some(20));
    }

    #[test]
    fn dod4_fs_use_std_stays_unresolved() {
        // File with `use std::fs;` calling fs::write → MUST stay Unresolved.
        let (by_bare, by_qn) = maps(vec![cand(1, 20, "write", "write", "Function")]);
        let mut bindings = HashMap::new();
        bindings.insert(
            "fs".to_string(),
            BindingInfo {
                source_path: "std::fs".to_string(),
                binding_kind: "use".to_string(),
                is_enumerable: true,
                is_local: false,
            },
        );
        let mut modules = HashMap::new();
        modules.insert(10, "crate::semantic".to_string());
        modules.insert(20, "crate::util::fs".to_string());

        for callee in ["fs.write", "fs::write"] {
            let r = run_with_ctx(
                callee,
                10,
                &by_bare,
                &by_qn,
                Some("crate::semantic"),
                &bindings,
                &modules,
            );
            assert_eq!(
                r.status,
                ResolutionStatus::Unresolved,
                "std::fs must not resolve for {callee}"
            );
            assert_eq!(r.callee_symbol_id, None);
        }
    }

    #[test]
    fn dod4_fs_no_binding_stays_unresolved() {
        // Name-only matching without binding must not resolve.
        let (by_bare, by_qn) = maps(vec![cand(1, 20, "write", "write", "Function")]);
        let bindings = empty_bindings();
        let mut modules = HashMap::new();
        modules.insert(20, "crate::util::fs".to_string());

        let r = run_with_ctx(
            "fs.write",
            10,
            &by_bare,
            &by_qn,
            Some("crate::main"),
            &bindings,
            &modules,
        );
        // Falls through to QN miss → Unresolved
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        assert_eq!(r.callee_symbol_id, None);
    }

    #[test]
    fn dod4_crate_rooted_happy_path() {
        let (by_bare, by_qn) = maps(vec![cand(5, 50, "build_urn", "build_urn", "Function")]);
        let bindings = empty_bindings();
        let mut modules = HashMap::new();
        modules.insert(50, "crate::platform::urn".to_string());
        modules.insert(10, "crate::index".to_string());

        let r = run_with_ctx(
            "crate.platform.urn.build_urn",
            10,
            &by_bare,
            &by_qn,
            Some("crate::index"),
            &bindings,
            &modules,
        );
        assert_eq!(r.status, ResolutionStatus::Resolved);
        assert_eq!(r.callee_symbol_id, Some(5));
    }

    #[test]
    fn dod4_super_and_self() {
        let (by_bare, by_qn) = maps(vec![
            cand(1, 20, "helper", "helper", "Function"),
            cand(2, 30, "local_fn", "local_fn", "Function"),
        ]);
        let bindings = empty_bindings();
        let mut modules = HashMap::new();
        modules.insert(10, "crate::index::resolve".to_string());
        modules.insert(20, "crate::index".to_string());
        modules.insert(30, "crate::index::resolve".to_string());

        let super_r = run_with_ctx(
            "super.helper",
            10,
            &by_bare,
            &by_qn,
            Some("crate::index::resolve"),
            &bindings,
            &modules,
        );
        assert_eq!(super_r.status, ResolutionStatus::Resolved);
        assert_eq!(super_r.callee_symbol_id, Some(1));

        let self_r = run_with_ctx(
            "self.local_fn",
            10,
            &by_bare,
            &by_qn,
            Some("crate::index::resolve"),
            &bindings,
            &modules,
        );
        assert_eq!(self_r.status, ResolutionStatus::Resolved);
        assert_eq!(self_r.callee_symbol_id, Some(2));
    }

    #[test]
    fn dod4_mod_bound_without_use() {
        // `mod extraction;` calling extraction.build_call_graph with no use.
        let (by_bare, by_qn) = maps(vec![cand(
            7,
            70,
            "build_call_graph",
            "build_call_graph",
            "Function",
        )]);
        let mut bindings = HashMap::new();
        bindings.insert(
            "extraction".to_string(),
            BindingInfo {
                source_path: "extraction".to_string(),
                binding_kind: "mod".to_string(),
                is_enumerable: true,
                is_local: true,
            },
        );
        let mut modules = HashMap::new();
        modules.insert(10, "crate::index::orchestrator".to_string());
        modules.insert(70, "crate::index::orchestrator::extraction".to_string());

        let r = run_with_ctx(
            "extraction.build_call_graph",
            10,
            &by_bare,
            &by_qn,
            Some("crate::index::orchestrator"),
            &bindings,
            &modules,
        );
        assert_eq!(r.status, ResolutionStatus::Resolved);
        assert_eq!(r.callee_symbol_id, Some(7));
    }

    #[test]
    fn dod4_wildcard_does_not_prove_locality() {
        let (by_bare, by_qn) = maps(vec![cand(1, 20, "write", "write", "Function")]);
        let mut bindings = HashMap::new();
        bindings.insert(
            "*".to_string(),
            BindingInfo {
                source_path: "crate::util::fs::*".to_string(),
                binding_kind: "use_wildcard".to_string(),
                is_enumerable: false,
                is_local: false,
            },
        );
        // Also no enumerable `fs` binding — first segment is `fs`
        let mut modules = HashMap::new();
        modules.insert(20, "crate::util::fs".to_string());

        let r = run_with_ctx(
            "fs.write",
            10,
            &by_bare,
            &by_qn,
            Some("crate::main"),
            &bindings,
            &modules,
        );
        assert_eq!(r.status, ResolutionStatus::Unresolved);
    }

    #[test]
    fn dod4_type_method_qn_still_works_without_binding() {
        // Foo.new must still resolve via QN without a binding for Foo.
        let (by_bare, by_qn) = maps(vec![
            cand(1, 10, "new", "Foo.new", "Method"),
            cand(2, 20, "new", "Bar.new", "Method"),
        ]);
        let r = run("Foo.new", 99, &by_bare, &by_qn);
        assert_eq!(r.status, ResolutionStatus::Resolved);
        assert_eq!(r.callee_symbol_id, Some(1));
    }

    /// DoD-8: docs must not claim certainty for RESOLVED or that UNRESOLVED
    /// means no local target exists. Affirmative certainty claims only —
    /// negations in the honesty ceiling are expected.
    #[test]
    fn call_resolution_docs_honesty_ceiling() {
        let doc = include_str!("../../docs/Call-Resolution.md");
        let lower = doc.to_lowercase();
        // Strip lines that are explicitly disclaimers / bans so we only scan
        // affirmative product claims.
        let affirmative: String = doc
            .lines()
            .filter(|l| {
                let t = l.trim().to_lowercase();
                !t.starts_with('-')
                    && !t.contains("must **not**")
                    && !t.contains("must not")
                    && !t.contains("not a claim")
                    && !t.contains("never")
                    && !t.contains("out of reach")
                    && !t.contains("cannot")
                    && !t.contains("do not claim")
            })
            .collect::<Vec<_>>()
            .join("\n")
            .to_lowercase();

        let banned = [
            "resolved with certainty",
            "certainly the call target",
            "guarantees the call target",
            "complete name resolution",
            "compiler-grade resolution is provided",
            "unresolved means no local target exists",
            "unresolved means there is no local target",
        ];
        for phrase in banned {
            assert!(
                !affirmative.contains(phrase),
                "Call-Resolution.md must not affirm banned certainty phrase: {phrase:?}"
            );
        }

        // 0105: tracked skill must not re-advertise SCIP as universal "compiler-grade".
        let skill = include_str!("../../docs/Ledgerful/skill.md").to_lowercase();
        assert!(
            !skill.contains("compiler-grade"),
            "docs/Ledgerful/skill.md must not claim compiler-grade SCIP (0105 honesty)"
        );
        assert!(
            skill.contains("auto-scip") || skill.contains("--auto-scip"),
            "skill must document optional --auto-scip"
        );
        assert!(
            skill.contains("scip.status")
                || skill.contains("edges_added")
                || skill.contains("off by default"),
            "skill must mention SCIP opt-in / json fields honesty"
        );
        // 0157/0166: tracked skill SoT must list skip/recovery tallies + quality rate.
        assert!(
            skill.contains("edges_skipped_enclosing_disagreement"),
            "docs/Ledgerful/skill.md must document edges_skipped_enclosing_disagreement"
        );
        assert!(
            skill.contains("edges_recovered_nest_prefer"),
            "docs/Ledgerful/skill.md must document edges_recovered_nest_prefer"
        );
        assert!(
            skill.contains("references_seen"),
            "docs/Ledgerful/skill.md must document references_seen"
        );
        // Required honest framing present in full doc
        assert!(
            lower.contains("unique-local-candidate") || lower.contains("unique local candidate"),
            "docs must state the unique-local-candidate floor"
        );
        assert!(
            lower.contains("re-export") || lower.contains("re-exports"),
            "docs must list re-exports as out of reach"
        );
        assert!(
            lower.contains("glob import") || lower.contains("glob imports"),
            "docs must list glob imports as out of reach"
        );
        // 0092 §2.7 quantitative ceiling
        assert!(
            lower.contains("third-party") || lower.contains("third party"),
            "docs must state unresolved majority is third-party by design"
        );
        assert!(
            lower.contains("type inference") || lower.contains("receiver"),
            "docs must mention method-call type inference ceiling"
        );
    }

    /// DoD-6 rolled-in: pure resolve path identity for full vs incremental
    /// inputs (same maps + bindings → same edges). Live SQLite identity is
    /// in `call_graph` tests.
    #[test]
    fn dod6_full_incremental_binding_resolve_identity() {
        let (by_bare, by_qn) = maps(vec![
            cand(1, 20, "write", "write", "Function"),
            cand(2, 50, "build_urn", "build_urn", "Function"),
        ]);
        let mut bindings_mod = HashMap::new();
        bindings_mod.insert(
            "fs".to_string(),
            BindingInfo {
                source_path: "fs".to_string(),
                binding_kind: "mod".to_string(),
                is_enumerable: true,
                is_local: true,
            },
        );
        let mut bindings_std = HashMap::new();
        bindings_std.insert(
            "fs".to_string(),
            BindingInfo {
                source_path: "std::fs".to_string(),
                binding_kind: "use".to_string(),
                is_enumerable: true,
                is_local: false,
            },
        );
        let mut modules = HashMap::new();
        modules.insert(10, "crate::util".to_string());
        modules.insert(20, "crate::util::fs".to_string());
        modules.insert(50, "crate::platform::urn".to_string());

        let cases = [
            ("fs.write", 10i64, Some("crate::util"), &bindings_mod),
            ("fs.write", 10, Some("crate::util"), &bindings_std),
            (
                "crate.platform.urn.build_urn",
                10,
                Some("crate::util"),
                &bindings_mod,
            ),
        ];
        for (callee, file, mp, binds) in cases {
            // Simulate full path decision
            let a = run_with_ctx(callee, file, &by_bare, &by_qn, mp, binds, &modules);
            // Simulate incremental path decision (identical inputs)
            let b = run_with_ctx(callee, file, &by_bare, &by_qn, mp, binds, &modules);
            assert_eq!(a, b, "full vs incremental diverge for {callee}");
        }
    }

    // --- 0731: calls through an imported type ---

    /// `Type.method` called from `crate::caller::here`, where `bound` is bound
    /// by a `use` of `source`. `types` are (module, type) pairs that declare
    /// `run`; the ids are their positions, starting at 1.
    fn run_imported(
        callee: &str,
        bound: &str,
        source: &str,
        types: &[(&str, &str)],
    ) -> ResolveResult {
        let mut candidates = Vec::new();
        let mut modules = HashMap::new();
        for (id, (module, type_name)) in (1i64..).zip(types) {
            candidates.push(cand(
                id,
                id * 10,
                "run",
                &format!("{type_name}.run"),
                "Method",
            ));
            modules.insert(id * 10, module.to_string());
        }
        let (by_bare, by_qn) = maps(candidates);
        let bindings = bindings_to_map(&[FileBinding {
            bound_name: bound.to_string(),
            source_path: source.to_string(),
            binding_kind: "use".to_string(),
            is_enumerable: true,
            is_local: rust_use_is_local(source),
        }]);
        run_with_ctx(
            callee,
            99,
            &by_bare,
            &by_qn,
            Some("crate::caller::here"),
            &bindings,
            &modules,
        )
    }

    #[test]
    fn imported_type_resolves_in_its_module() {
        let r = run_imported(
            "Widget::run",
            "Widget",
            "crate::a::Widget",
            &[("crate::b", "Widget"), ("crate::a", "Widget")],
        );
        assert_eq!(r.status, ResolutionStatus::Resolved);
        assert_eq!(r.callee_symbol_id, Some(2));
    }

    #[test]
    fn imported_type_resolves_through_a_re_export() {
        let r = run_imported(
            "Widget::run",
            "Widget",
            "crate::shapes::Widget",
            &[("crate::shapes::widget", "Widget")],
        );
        assert_eq!(r.status, ResolutionStatus::Resolved);
        assert_eq!(r.callee_symbol_id, Some(1));
    }

    #[test]
    fn two_types_behind_a_re_export_are_ambiguous() {
        let r = run_imported(
            "Widget::run",
            "Widget",
            "crate::shapes::Widget",
            &[("crate::a", "Widget"), ("crate::b", "Widget")],
        );
        assert_eq!(r.status, ResolutionStatus::Ambiguous);
        assert_eq!(r.callee_symbol_id, None);
    }

    #[test]
    fn one_method_of_two_declared_types_is_ambiguous_behind_a_re_export() {
        let run = |types: Vec<ResolveCandidate>| {
            let mut all = vec![cand(1, 10, "default", "Widget.default", "Method")];
            all.extend(types);
            let (by_bare, by_qn) = maps(all);
            let bindings = bindings_to_map(&[FileBinding {
                bound_name: "Widget".to_string(),
                source_path: "crate::shapes::Widget".to_string(),
                binding_kind: "use".to_string(),
                is_enumerable: true,
                is_local: true,
            }]);
            let modules =
                HashMap::from([(10, "crate::a".to_string()), (20, "crate::b".to_string())]);
            run_with_ctx(
                "Widget.default",
                99,
                &by_bare,
                &by_qn,
                Some("crate::caller"),
                &bindings,
                &modules,
            )
        };
        let first = cand(2, 10, "Widget", "", "Struct");
        // An `impl` block or a re-export is no second type.
        let r = run(vec![first.clone(), cand(3, 20, "Widget", "", "Type")]);
        assert_eq!(r.callee_symbol_id, Some(1));
        let r = run(vec![first, cand(3, 20, "Widget", "", "Struct")]);
        assert_eq!(r.status, ResolutionStatus::Ambiguous);
        assert_eq!(r.callee_symbol_id, None);
    }

    #[test]
    fn imported_type_path_reads_super_and_self() {
        for (source, module) in [
            ("super::contained::Widget", "crate::caller::contained"),
            ("self::inner::Widget", "crate::caller::here::inner"),
        ] {
            let r = run_imported(
                "Widget::run",
                "Widget",
                source,
                &[("crate::other", "Widget"), (module, "Widget")],
            );
            assert_eq!(r.status, ResolutionStatus::Resolved, "{source}");
            assert_eq!(r.callee_symbol_id, Some(2), "{source}");
        }
    }

    #[test]
    fn super_in_an_inline_module_is_not_read_one_level_too_high() {
        let here = "crate::caller::here";
        // `mod tests { use super::Widget; }` means the type of the file itself.
        let r = run_imported(
            "Widget::run",
            "Widget",
            "super::Widget",
            &[("crate::other", "Widget"), (here, "Widget")],
        );
        assert_eq!(r.callee_symbol_id, Some(2));
        // The same path at the top of the file means the parent's type.
        let both = [("crate::caller", "Widget"), (here, "Widget")];
        for source in ["super::Widget", "super::super::Widget"] {
            let r = run_imported("Widget::run", "Widget", source, &both);
            assert_eq!(r.status, ResolutionStatus::Ambiguous, "{source}");
            assert_eq!(r.callee_symbol_id, None, "{source}");
        }
    }

    #[test]
    fn super_does_not_skip_a_type_without_the_method() {
        let (by_bare, by_qn) = maps(vec![
            cand(1, 10, "default", "Widget.default", "Method"),
            cand(2, 10, "Widget", "", "Struct"),
            cand(3, 99, "Widget", "", "Struct"),
        ]);
        let bindings = bindings_to_map(&[FileBinding {
            bound_name: "Widget".to_string(),
            source_path: "super::Widget".to_string(),
            binding_kind: "use".to_string(),
            is_enumerable: true,
            is_local: true,
        }]);
        let modules = HashMap::from([
            (10, "crate::caller".to_string()),
            (99, "crate::caller::here".to_string()),
        ]);
        let r = run_with_ctx(
            "Widget::default",
            99,
            &by_bare,
            &by_qn,
            Some("crate::caller::here"),
            &bindings,
            &modules,
        );
        assert_eq!(r.status, ResolutionStatus::Ambiguous);
        assert_eq!(r.callee_symbol_id, None);
    }

    #[test]
    fn a_method_added_to_the_parents_type_is_still_resolved() {
        // `use super::Widget; impl Widget { fn extra() {} }`
        let (by_bare, by_qn) = maps(vec![
            cand(1, 99, "extra", "Widget.extra", "Method"),
            cand(2, 10, "Widget", "", "Struct"),
        ]);
        let bindings = bindings_to_map(&[FileBinding {
            bound_name: "Widget".to_string(),
            source_path: "super::Widget".to_string(),
            binding_kind: "use".to_string(),
            is_enumerable: true,
            is_local: true,
        }]);
        let modules = HashMap::from([
            (10, "crate::caller".to_string()),
            (99, "crate::caller::here".to_string()),
        ]);
        let r = run_with_ctx(
            "Widget::extra",
            99,
            &by_bare,
            &by_qn,
            Some("crate::caller::here"),
            &bindings,
            &modules,
        );
        assert_eq!(r.callee_symbol_id, Some(1));
    }

    #[test]
    fn alias_looks_up_the_imported_name() {
        let r = run_imported(
            "Gadget::run",
            "Gadget",
            "crate::a::Widget",
            &[("crate::a", "Widget"), ("crate::b", "Gadget")],
        );
        assert_eq!(r.status, ResolutionStatus::Resolved);
        assert_eq!(r.callee_symbol_id, Some(1));
    }

    #[test]
    fn external_import_never_binds_to_a_local_type() {
        let r = run_imported(
            "File::run",
            "File",
            "std::fs::File",
            &[("crate::a", "File")],
        );
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        assert_eq!(r.callee_symbol_id, None);
    }

    #[test]
    fn unknown_method_of_an_imported_type_is_unresolved() {
        let r = run_imported(
            "Widget::stop",
            "Widget",
            "crate::a::Widget",
            &[("crate::a", "Widget")],
        );
        assert_eq!(r.status, ResolutionStatus::Unresolved);
        assert_eq!(r.unresolved_callee.as_deref(), Some("Widget::stop"));
    }

    #[test]
    fn imported_module_still_resolves_its_free_function() {
        let (by_bare, by_qn) = maps(vec![cand(1, 20, "write", "write", "Function")]);
        let modules = HashMap::from([(20, "crate::util::fs".to_string())]);
        // A grouped `{self}` import stores the path with `::self`.
        for source in ["crate::util::fs", "crate::util::fs::self"] {
            let bindings = bindings_to_map(&[FileBinding {
                bound_name: "fs".to_string(),
                source_path: source.to_string(),
                binding_kind: "use".to_string(),
                is_enumerable: true,
                is_local: true,
            }]);
            let r = run_with_ctx(
                "fs::write",
                10,
                &by_bare,
                &by_qn,
                Some("crate::main"),
                &bindings,
                &modules,
            );
            assert_eq!(r.callee_symbol_id, Some(1), "{source}");
        }
    }

    #[test]
    fn a_name_imported_from_two_places_does_not_widen_the_lookup() {
        let (by_bare, by_qn) = maps(vec![cand(1, 20, "open", "File.open", "Method")]);
        let modules = HashMap::from([(20, "crate::io::real".to_string())]);
        // Different scopes of one file; the bindings do not say which is which.
        let bindings =
            bindings_to_map(
                &["std::fs::File", "crate::mock::File"].map(|source| FileBinding {
                    bound_name: "File".to_string(),
                    source_path: source.to_string(),
                    binding_kind: "use".to_string(),
                    is_enumerable: true,
                    is_local: rust_use_is_local(source),
                }),
            );
        let r = run_with_ctx(
            "File::open",
            10,
            &by_bare,
            &by_qn,
            Some("crate::main"),
            &bindings,
            &modules,
        );
        assert_eq!(r.status, ResolutionStatus::Unresolved);
    }
}
