//! What is known about the previous version of each changed file (0720).
//! Lives for one run only: never serialized.

use super::{ChangedFile, ImpactPacket};
use crate::index::env_schema::EnvVarDep;
use crate::index::graph_commit::CallGraphCommit;
use crate::index::symbols::Symbol;
use crate::index::test_mapping::is_test_path;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangeBasis {
    /// Commit the run compares with. `None` means `HEAD`.
    pub base_commit: Option<String>,
    /// Commit that holds the new side of a range run. The run reads the files on
    /// disk, so a file that differs from this commit is not compared.
    pub head_commit: Option<String>,
    /// Keyed by `ChangedFile::path`. `None` until loaded.
    pub files: Option<BTreeMap<PathBuf, FileBasis>>,
    /// The entries of `env_var_deps` whose file is proven not to have referred to
    /// the variable before. Another changed file may have.
    pub new_env_vars: BTreeSet<EnvVarDep>,
    /// The entries of `env_var_deps` whose file referred to the variable before,
    /// and has no line with a reference now that did not stand there. In neither
    /// set: such a line is new or edited, or the previous version is not known.
    pub kept_env_vars: BTreeSet<EnvVarDep>,
    /// The changed file of each entry of `env_var_deps`.
    pub env_dep_files: BTreeMap<EnvVarDep, PathBuf>,
    /// The names that count as declared. Empty on prospective runs.
    pub declared_env_vars: BTreeSet<String>,
    /// The entries of `env_var_deps` that stand in the code of a test, as
    /// [`ImpactPacket::is_test_code`] tells it.
    pub test_env_vars: BTreeSet<EnvVarDep>,
    /// The routes and data models that changed, keyed by `ChangedFile::path`.
    /// A file without an entry was not compared: all of them count.
    pub surfaces: Option<BTreeMap<PathBuf, SurfaceChanges>>,
    /// Every changed `Cargo.toml`, `package.json` and `go.mod`. `None` until
    /// compared.
    pub manifests: Option<Vec<ManifestChange>>,
    /// Changed paths with no file on disk to read, such as a planned path or a
    /// directory. Not reading them says nothing about the code.
    pub nothing_to_read: BTreeSet<PathBuf>,
    /// The imports that led to a file that the change takes away and lead to
    /// none now, the certain and the unchanged importers first (0820).
    pub gone_imports: Vec<GoneImport>,
    /// The imports of a name that a changed file no longer offers, in the same
    /// order (0821).
    pub gone_names: Vec<GoneName>,
    /// The changed or removed functions whose callers were looked for, keyed by
    /// `BlastEdge::callee_id`.
    pub callees: BTreeMap<i64, Callee>,
    /// The call graph is complete and no limit cut the callers of `callees`.
    /// `false` also when that is not known (0824).
    pub callers_searched: bool,
    /// Files that use one of `callees` outside any function.
    pub file_users: BTreeSet<(PathBuf, i64)>,
    /// (file, name) by which a file with a route handler written in place
    /// imports a function that is gone.
    pub removed_imports: BTreeSet<(String, String)>,
    /// The call graph against the examined commit. `None` when the index holds
    /// no call.
    pub call_graph: Option<CallGraphCommit>,
    /// Caller files of a stale call graph that do not exist and are not listed.
    pub callers_left_out: usize,
}

impl ChangeBasis {
    /// What to say when the call graph is of another commit.
    pub(crate) fn call_graph_warning(&self) -> Option<String> {
        self.call_graph.as_ref()?.warning(self.callers_left_out)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoneImport {
    pub importer: String,
    /// The import, such as `./a`, `.a` or `mod a`.
    pub written: String,
    /// The place may fail on purpose.
    pub optional: bool,
    /// The importer is part of the change.
    pub in_change: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoneName {
    pub importer: String,
    /// The name that is taken, such as `LIMIT` or `default`.
    pub name: String,
    /// The module as written, such as `./a` or `.a`.
    pub written: String,
    /// The place may fail on purpose.
    pub optional: bool,
    /// The importer is part of the change.
    pub in_change: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Callee {
    pub file: String,
    /// The qualified name, or the bare one when there is no other.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestChange {
    pub path: PathBuf,
    pub difference: ManifestDifference,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestDifference {
    Added,
    Deleted,
    /// Empty when no declared dependency differs, or when that is not known.
    Dependencies(Vec<DependencyChange>),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct DependencyChange {
    pub name: String,
    /// The section after the change, or before it for a removal.
    pub kind: DependencyKind,
    pub edit: DependencyEdit,
}

/// What a dependency is used for, the strongest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DependencyKind {
    Normal,
    Build,
    Development,
}

/// Requirements carry no URL credentials.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum DependencyEdit {
    Added {
        requirement: String,
    },
    Changed {
        old: String,
        new: String,
    },
    Removed,
    /// Something differs that the shown requirement does not tell.
    Settings,
    Moved {
        from: DependencyKind,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SurfaceChanges {
    /// `None` when the routes could not be compared.
    pub routes: Option<Vec<RouteChange>>,
    /// `None` when the data models could not be compared.
    pub models: Option<Vec<ModelChange>>,
}

/// A route that is new, different or removed, or whose handler changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteChange {
    pub method: String,
    pub path_pattern: String,
    pub framework: String,
    /// The prefix that the file itself gives the route.
    pub own_prefix: Option<String>,
    /// As `ApiRoute::router`.
    pub router: Option<String>,
    pub removed: bool,
    /// No route of this method and path was there before.
    pub added: bool,
}

/// A data model that is new, different or removed, or whose declaration changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChange {
    pub name: String,
    /// As `DataModel::model_kind`.
    pub kind: String,
    pub removed: bool,
    /// No model of this name was there before.
    pub added: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileBasis {
    pub previous: PreviousContent,
    /// The run has a range head and the file on disk is not as that commit
    /// holds it.
    pub other_on_disk: bool,
    pub previous_symbols: Option<Vec<Symbol>>,
    pub comparison: SymbolComparison,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SymbolComparison {
    /// A current symbol with no entry here is unknown.
    pub symbol_changes: BTreeMap<SymbolId, SymbolChange>,
    /// Edited classes of which only functions inside differ: the head, the
    /// decorators, the fields and the other statements are as before (0899).
    pub only_members_changed: BTreeSet<SymbolId>,
    /// Current symbols that were public before and are no longer, whether
    /// private now or narrower, such as `pub(crate)`.
    pub narrowed: BTreeSet<SymbolId>,
    /// Current symbols that are private now and were `pub(crate)` or the like.
    pub narrowed_internal: BTreeSet<SymbolId>,
    /// Public symbols, entry points and handlers that are no longer found.
    pub missing: Vec<Symbol>,
    /// Both versions were read without syntax errors, or the file was deleted,
    /// so `missing` are removals.
    pub removal_proven: bool,
    /// Functions and methods, private ones too, that are proven removed and did
    /// not move to another changed file.
    pub removed_callables: Vec<Symbol>,
    /// Those that left but that another changed file gained, by kind and name:
    /// a call that names the old place is broken all the same.
    pub moved_callables: Vec<Symbol>,
    /// As `removed_callables`, for classes (0901). They have a field of their
    /// own: the readers of that one ask for functions.
    pub removed_classes: Vec<Symbol>,
    /// As `moved_callables`, for classes.
    pub moved_classes: Vec<Symbol>,
    /// Code outside all symbols and what stands in front of them differs.
    pub outside_changed: bool,
    /// A symbol that gets no reason of its own was edited, added or removed.
    pub private_changed: bool,
    /// Both versions were read without syntax errors, and their code outside
    /// `#[cfg(test)]` items is the same: at most tests were edited.
    pub production_unchanged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviousContent {
    /// The file is new: there was no previous version.
    Absent,
    Text(String),
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolChange {
    Unchanged,
    Modified,
    Added,
}

/// Survives `finalize`, which re-sorts symbols.
pub type SymbolId = (String, Option<i32>);

/// One entry per path. A path is listed twice when it is renamed or added in
/// the index and edited again in the work tree; the rename (or addition) says
/// where the file came from, whatever the order of the entries.
pub(crate) fn primary_changes(changes: &[ChangedFile]) -> Vec<&ChangedFile> {
    fn rank(change: &ChangedFile) -> (u8, Option<&PathBuf>) {
        let status = match change.status.as_str() {
            "Renamed" => 0,
            "Added" => 1,
            "Modified" => 2,
            _ => 3,
        };
        (status, change.old_path.as_ref())
    }

    let mut by_path: BTreeMap<&PathBuf, &ChangedFile> = BTreeMap::new();
    for change in changes {
        by_path
            .entry(&change.path)
            .and_modify(|kept| {
                if rank(change) < rank(kept) {
                    *kept = change;
                }
            })
            .or_insert(change);
    }
    by_path.into_values().collect()
}

/// Stable match key: always `Kind:qualified_or_name` so kind is never dropped
/// when `qualified_name` is set (R1-05).
pub(crate) fn symbol_match_key(sym: &Symbol) -> String {
    let name = sym.qualified_name.as_deref().unwrap_or(sym.name.as_str());
    format!("{:?}:{}", sym.kind, name)
}

/// What a symbol has in common with its counterpart in another version: kind and
/// name, and whether it exists only in tests. A test that has the name of the
/// function it tests is `tests::render` only as long as that one exists, so the
/// modules and functions in front of the name do not count.
pub(crate) fn counterpart_key(sym: &Symbol) -> (String, bool) {
    let key = if has_path_name(sym) {
        format!("{:?}:{}", sym.kind, sym.name)
    } else {
        symbol_match_key(sym)
    };
    (key, sym.is_in_tests())
}

/// An item of the tests whose file has one of the same name outside them:
/// `tests::render`.
pub(crate) fn is_test_twin(sym: &Symbol) -> bool {
    sym.is_in_tests() && has_path_name(sym)
}

/// `tests::render` or `one::help`: named so only as long as it has a namesake.
fn has_path_name(sym: &Symbol) -> bool {
    sym.qualified_name
        .as_ref()
        .filter(|qualified| !qualified.starts_with("crate::"))
        .and_then(|qualified| qualified.strip_suffix(sym.name.as_str()))
        .is_some_and(|front| front.ends_with("::"))
}

pub(crate) fn symbol_id(sym: &Symbol) -> SymbolId {
    (symbol_match_key(sym), sym.byte_start)
}

impl ImpactPacket {
    /// How `sym` of `file` changed, or `None` when that is not known.
    pub(crate) fn symbol_change(&self, file: &ChangedFile, sym: &Symbol) -> Option<SymbolChange> {
        if self.analysis_mode == "prospective" {
            return None;
        }
        if file.status == "Added" {
            return Some(SymbolChange::Added);
        }
        self.symbol_comparison(file)?
            .symbol_changes
            .get(&symbol_id(sym))
            .copied()
    }

    /// Whether `sym` of `file` is an edited class of which only functions inside
    /// differ (0899).
    pub(crate) fn only_members_changed(&self, file: &ChangedFile, sym: &Symbol) -> bool {
        self.symbol_comparison(file)
            .is_some_and(|comparison| comparison.only_members_changed.contains(&symbol_id(sym)))
    }

    /// Only code that a normal build leaves out was edited in `file`.
    pub(crate) fn production_unchanged(&self, file: &ChangedFile) -> bool {
        self.symbol_comparison(file)
            .is_some_and(|comparison| comparison.production_unchanged)
    }

    /// Whether all that was edited in `file` is code of tests: it is a test file,
    /// or a Rust file whose code outside its tests is as before.
    pub(crate) fn is_test_code(&self, file: &ChangedFile) -> bool {
        is_test_path(&file.path.to_string_lossy()) || self.production_unchanged(file)
    }

    pub(crate) fn symbol_comparison(&self, file: &ChangedFile) -> Option<&SymbolComparison> {
        if self.analysis_mode == "prospective" {
            return None;
        }
        let basis = self.change_basis.files.as_ref()?.get(&file.path)?;
        Some(&basis.comparison)
    }
}
