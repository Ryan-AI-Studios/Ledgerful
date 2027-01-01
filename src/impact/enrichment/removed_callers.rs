//! Calls that still name a function that the change removed (0767), and calls
//! that still make an object of a removed class (0901).
//!
//! An index from before the edit still has the function and the calls bound to
//! it. A newer one has only the calls, with the name as written, so such a call
//! counts only when what was written says which function it means.

use crate::impact::enrichment::blast::{RawEdge, in_tests, normalize_path};
use crate::impact::enrichment::previous_version::{blank_out, disk_holds};
use crate::impact::packet::{Callee, ChangedFile, ImpactPacket, primary_changes};
use crate::index::call_facts::ASSIGNED;
use crate::index::languages;
use crate::index::languages::go::GoNames;
use crate::index::resolve::{
    Family, FileBindings, ImportIndex, PathTarget, file_family, go_package_folder,
    normalize_callee_name,
};
use crate::index::rows::load_all_file_bindings;
use crate::index::std_methods::is_std_method;
use crate::index::symbols::{Symbol, SymbolKind};
use crate::util::fs::read_to_string_with_encoding;
use miette::{IntoDiagnostic, Result};
use rusqlite::{Connection, Row, params};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

/// Put in front of the evidence of a call whose target is gone.
pub(crate) const REMOVED_EVIDENCE: &str = "target_removed:";

/// The removed functions and classes of one change and the calls that still
/// name them.
#[derive(Debug, Default)]
pub(crate) struct RemovedCallers {
    /// One id below zero for each removed function: no index row has one.
    pub(super) ids: BTreeSet<i64>,
    /// The removed function of each id.
    pub(super) callees: BTreeMap<i64, Callee>,
    /// The files that lost them.
    pub(super) files: BTreeSet<String>,
    pub(super) edges: Vec<RawEdge>,
    /// (registration file, name) for each removed function that a file with a
    /// handler written in place still imports: see [`removed_imports`].
    pub(crate) imports: BTreeSet<(String, String)>,
}

/// A removed function or class.
struct Target {
    /// Where the previous version was, and where the file is now.
    path: String,
    new_path: String,
    name: String,
    qualified: Option<String>,
    method: bool,
    /// A class, which a call makes an object of.
    class: bool,
    /// It existed only in tests.
    test: bool,
    /// Another changed file gained one like it: only a call whose path or
    /// import names the old file counts.
    moved: bool,
    /// The index still has its row, so the calls that mean it are bound to it.
    held: bool,
    family: Option<Family>,
    /// The ids of both paths, as the imports know them.
    files: Vec<i64>,
}

impl Target {
    fn id(index: usize) -> i64 {
        -1 - index as i64
    }

    fn qualified_or_name(&self) -> &str {
        self.qualified.as_deref().unwrap_or(&self.name)
    }

    /// The type of a method, without what is in front of it.
    fn owner(&self) -> Option<&str> {
        let (owner, _) = self.qualified.as_deref()?.rsplit_once('.')?;
        owner.rsplit('.').next()
    }
}

/// One stored call with its caller.
struct Call {
    caller_id: i64,
    caller_name: String,
    caller_qualified: String,
    file_id: i64,
    file: String,
    written: String,
    kind: String,
    status: String,
    evidence: String,
    confidence: f64,
    /// First line of the caller, when the index has it.
    line: Option<u32>,
}

fn select_calls() -> String {
    let caller = super::blast::told_name("ps");
    format!(
        "SELECT se.caller_symbol_id, {caller}, ps.qualified_name,
        se.caller_file_id, pf.file_path, IFNULL(se.unresolved_callee, ''), se.call_kind,
        se.resolution_status, IFNULL(se.evidence, ''), se.confidence, ps.line_start
    FROM structural_edges se
    JOIN project_symbols ps ON se.caller_symbol_id = ps.id
    JOIN project_files pf ON se.caller_file_id = pf.id"
    )
}

fn to_call(row: &Row<'_>) -> rusqlite::Result<Call> {
    Ok(Call {
        caller_id: row.get(0)?,
        caller_name: row.get(1)?,
        caller_qualified: row.get(2)?,
        file_id: row.get(3)?,
        file: normalize_path(&row.get::<_, String>(4)?),
        written: row.get(5)?,
        kind: row.get(6)?,
        status: row.get(7)?,
        evidence: row.get(8)?,
        confidence: row.get(9)?,
        line: row.get(10)?,
    })
}

/// The calls that still name a function that the change removed. The previous
/// versions must be loaded.
pub(crate) fn find(
    conn: &Connection,
    project_root: &Path,
    packet: &ImpactPacket,
) -> Result<RemovedCallers> {
    let mut targets = removed_functions(packet);
    if targets.is_empty() {
        return Ok(RemovedCallers::default());
    }

    let mut paths: HashMap<i64, String> = conn
        .prepare("SELECT id, file_path FROM project_files")
        .into_diagnostic()?
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                normalize_path(&row.get::<_, String>(1)?),
            ))
        })
        .into_diagnostic()?
        .collect::<rusqlite::Result<_>>()
        .into_diagnostic()?;
    let mut ids: HashMap<String, i64> = paths.iter().map(|(id, p)| (p.clone(), *id)).collect();
    // A newer index does not list a deleted file; imports still name it.
    let mut unlisted = 0;
    for target in &mut targets {
        let id = *ids.entry(target.path.clone()).or_insert_with(|| {
            unlisted -= 1;
            paths.insert(unlisted, target.path.clone());
            unlisted
        });
        target.files = std::iter::once(id)
            .chain(ids.get(&target.new_path).copied().filter(|new| *new != id))
            .collect();
    }

    // The rows of the removed functions that an older index still has. In a newer
    // one, a test of the same name can have the row.
    let mut gone: BTreeMap<i64, usize> = BTreeMap::new();
    {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT ps.id FROM project_symbols ps
                 JOIN project_files pf ON ps.file_id = pf.id
                 WHERE pf.file_path = ?1 AND ps.symbol_name = ?2 AND ps.qualified_name = ?3
                   AND CASE WHEN ?5 THEN ps.symbol_kind = 'Class'
                       ELSE ps.symbol_kind IN ('Function', 'Method') END
                   AND {} = ?4",
                in_tests("ps")
            ))
            .into_diagnostic()?;
        for (index, target) in targets.iter_mut().enumerate() {
            for path in [&target.path, &target.new_path] {
                let rows = stmt
                    .query_map(
                        params![
                            path,
                            target.name,
                            target.qualified_or_name(),
                            target.test,
                            target.class
                        ],
                        |row| row.get::<_, i64>(0),
                    )
                    .into_diagnostic()?;
                for row in rows {
                    let row = row.into_diagnostic()?;
                    target.held = true;
                    // The seed of the new function finds the calls of a moved one.
                    if !target.moved {
                        gone.insert(row, index);
                    }
                }
            }
        }
    }

    // Callers that the change removed itself.
    let deleted: HashSet<String> = primary_changes(&packet.changes)
        .iter()
        .filter(|c| c.status == "Deleted")
        .map(|c| normalize_path(&c.path.to_string_lossy()))
        .collect();
    let removed: HashSet<(&str, &str)> = targets
        .iter()
        .flat_map(|t| [&t.path, &t.new_path].map(|path| (path.as_str(), t.qualified_or_name())))
        .collect();
    let remains = |call: &Call| {
        let qualified = if call.caller_qualified.is_empty() {
            &call.caller_name
        } else {
            &call.caller_qualified
        };
        !deleted.contains(&call.file)
            && !removed.contains(&(call.file.as_str(), qualified.as_str()))
    };

    let mut listed: Vec<(Call, usize)> = Vec::new();
    let mut bound = conn
        .prepare(&format!(
            "{} WHERE se.callee_symbol_id = ?1",
            select_calls()
        ))
        .into_diagnostic()?;
    for (&symbol_id, &index) in &gone {
        for call in bound.query_map([symbol_id], to_call).into_diagnostic()? {
            let call = call.into_diagnostic()?;
            if remains(&call) {
                listed.push((call, index));
            }
        }
    }

    // Only a function without a row is looked for among the other calls, and
    // every class: not every call that makes one is linked to it (0899). A bound
    // method call of a chain needs the imports too.
    let finder_runs = targets.iter().any(|t| !t.held || t.class);
    let mut bindings = None;
    if finder_runs
        || listed
            .iter()
            .any(|(call, _)| !method_chain(call).is_empty())
    {
        let imports = ImportIndex::new(
            project_root,
            paths.iter().map(|(id, path)| (*id, path.as_str())),
        );
        let loaded = load_all_file_bindings(conn)?;
        listed.retain(|(call, _)| {
            !of_another_crate(&imports, &loaded, call.file_id, &method_chain(call))
        });
        if finder_runs {
            let finder = Finder {
                root: project_root,
                imports,
                bindings: loaded,
                unique_names: unheld(conn, packet, &gone, &targets, "symbol_name")?,
                unique_qualified: unheld(conn, packet, &gone, &targets, "qualified_name")?,
                by_name: by_name(&targets),
                targets: &targets,
            };
            // One read of the calls without a target; a `DYNAMIC` one is a value.
            let mut unbound = conn
                .prepare(&format!(
                    "{}
                     WHERE se.callee_symbol_id IS NULL AND se.unresolved_callee IS NOT NULL
                       AND se.call_kind <> 'DYNAMIC'
                     ORDER BY se.id",
                    select_calls()
                ))
                .into_diagnostic()?;
            for call in unbound.query_map([], to_call).into_diagnostic()? {
                let call = call.into_diagnostic()?;
                if let Some(index) = finder.target_of(&call)
                    && remains(&call)
                {
                    listed.push((call, index));
                }
            }
            bindings = Some(finder.bindings);
        } else {
            bindings = Some(loaded);
        }
    }

    let mut edges = Vec::new();
    if !listed.is_empty() {
        let bindings = match bindings {
            Some(loaded) => loaded,
            None => load_all_file_bindings(conn)?,
        };
        let mut current = CurrentSources::new(project_root, packet);
        let classes = constructors_of(&targets);
        for (call, index) in listed {
            // Told once: who makes an object of a removed class is not told as a
            // caller of its constructor too.
            let index = classes
                .get(&index)
                .copied()
                .filter(|&class| {
                    targets.get(class).is_some_and(|class| {
                        makes_object(&call, &written_as(&bindings, call.file_id, &class.name))
                    })
                })
                .unwrap_or(index);
            let Some(target) = targets.get(index) else {
                continue;
            };
            // A function that its file still has from elsewhere still works,
            // for the callers that can see it there.
            if !target.method
                && target.family.is_some_and(|family| {
                    let private = [&target.path, &target.new_path]
                        .iter()
                        .any(|file| sees_private(family, &call.file, file));
                    current.still_has(&target.new_path, family, &target.name, private)
                })
            {
                continue;
            }
            let names = written_as(&bindings, call.file_id, &target.name);
            if !current.may_call(&call, &names, written_owner(&call, target)) {
                continue;
            }
            edges.push(RawEdge {
                caller_id: call.caller_id,
                caller_name: call.caller_name,
                caller_file: call.file,
                callee_id: Target::id(index),
                callee_name: target.name.clone(),
                callee_file: target.path.clone(),
                resolution_status: if call.status == "RESOLVED" {
                    "UNRESOLVED".to_string()
                } else {
                    call.status
                },
                evidence: format!("{REMOVED_EVIDENCE}{}", call.evidence),
                confidence: Some(call.confidence),
                caller_line: call.line,
            });
        }
    }

    // A moved one without a call of its old place changes nothing.
    let called: HashSet<i64> = edges.iter().map(|e| e.callee_id).collect();
    let (ids, files) = targets
        .iter()
        .enumerate()
        .filter(|(index, t)| !t.moved || called.contains(&Target::id(*index)))
        .map(|(index, t)| (Target::id(index), t.new_path.clone()))
        .unzip();
    let callees = targets
        .iter()
        .enumerate()
        .map(|(index, target)| {
            let callee = Callee {
                file: target.path.clone(),
                name: target.qualified_or_name().to_string(),
            };
            (Target::id(index), callee)
        })
        .collect();
    let imports = removed_imports(conn, project_root, packet, &paths, &targets)?;
    Ok(RemovedCallers {
        ids,
        callees,
        files,
        edges,
        imports,
    })
}

/// The names by which the files with a handler written in place import a removed
/// script function: the alias, or `u.name` for a whole module `u`. A call
/// outside any function has no edge, and a newer index has no `file_uses` row
/// for a function that is gone. A name that the file of the function still has
/// is not listed. A default import does not say which name it takes.
fn removed_imports(
    conn: &Connection,
    project_root: &Path,
    packet: &ImpactPacket,
    paths: &HashMap<i64, String>,
    targets: &[Target],
) -> Result<BTreeSet<(String, String)>> {
    let mut found = BTreeSet::new();
    let gone: Vec<&Target> = targets
        .iter()
        .filter(|target| !target.method && !target.class && target.family == Some(Family::Script))
        .collect();
    if gone.is_empty() {
        return Ok(found);
    }
    // A store without routes has no such file.
    let Ok(mut stmt) = conn.prepare(
        "SELECT DISTINCT handler_file_id FROM api_routes
         WHERE handler_symbol_id IS NULL AND handler_symbol_name = 'anonymous'",
    ) else {
        return Ok(found);
    };
    let files = stmt
        .query_map([], |row| row.get::<_, i64>(0))
        .into_diagnostic()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .into_diagnostic()?;
    if files.is_empty() {
        return Ok(found);
    }
    let imports = ImportIndex::new(
        project_root,
        paths.iter().map(|(id, path)| (*id, path.as_str())),
    );
    let bindings = load_all_file_bindings(conn)?;
    let mut current = CurrentSources::new(project_root, packet);
    for file_id in files {
        let Some(file) = paths.get(&file_id) else {
            continue;
        };
        for (bound, binding) in bindings.get(&file_id).into_iter().flatten() {
            let source = binding.source_path.as_str();
            let (module, member) = match source.split_once('#') {
                Some((module, member)) => (module, Some(member)),
                None => (source, None),
            };
            // `import * as u` or `const u = require(..)`.
            let whole = member.is_none()
                && (binding.binding_kind == "import_namespace" || binding.binding_kind == ASSIGNED);
            if member.is_none() && !whole {
                continue;
            }
            let Some(from) = imports.script_module(file_id, module) else {
                continue;
            };
            for target in &gone {
                if !target.files.contains(&from) || member.is_some_and(|m| m != target.name) {
                    continue;
                }
                let private = [&target.path, &target.new_path]
                    .iter()
                    .any(|of| sees_private(Family::Script, file, of));
                if current.still_has(&target.new_path, Family::Script, &target.name, private) {
                    continue;
                }
                let written = match member {
                    Some(_) => bound.clone(),
                    None => format!("{bound}.{}", target.name),
                };
                found.insert((file.clone(), written));
            }
        }
    }
    Ok(found)
}

fn removed_functions(packet: &ImpactPacket) -> Vec<Target> {
    let mut targets = BTreeMap::new();
    for change in primary_changes(&packet.changes) {
        let Some(comparison) = packet.symbol_comparison(change) else {
            continue;
        };
        let new_path = normalize_path(&change.path.to_string_lossy());
        let path = change.old_path.as_ref().map_or_else(
            || new_path.clone(),
            |old| normalize_path(&old.to_string_lossy()),
        );
        let family = file_family(&path);
        let removed = comparison.removed_callables.iter().map(|sym| (sym, false));
        let moved = comparison.moved_callables.iter().map(|sym| (sym, true));
        // Only Python and scripts link who makes an object to a class, and only
        // one that stands in no other class.
        let linked = matches!(family, Some(Family::Python | Family::Script));
        let removed_classes = comparison.removed_classes.iter().map(|sym| (sym, false));
        let moved_classes = comparison.moved_classes.iter().map(|sym| (sym, true));
        let classes = removed_classes.chain(moved_classes).filter(|(sym, _)| {
            linked && sym.qualified_name.as_ref().is_none_or(|q| *q == sym.name)
        });
        for (sym, moved) in removed.chain(moved).chain(classes) {
            let qualified = sym.qualified_name.clone().filter(|qn| *qn != sym.name);
            let class = sym.kind == SymbolKind::Class;
            let method = sym.kind == SymbolKind::Method
                || qualified.as_ref().is_some_and(|qn| qn.contains('.'));
            targets.insert(
                (path.clone(), qualified.clone(), sym.name.clone(), class),
                Target {
                    family,
                    path: path.clone(),
                    new_path: new_path.clone(),
                    name: sym.name.clone(),
                    qualified,
                    method,
                    class,
                    test: sym.is_in_tests(),
                    moved,
                    held: false,
                    files: Vec::new(),
                },
            );
        }
    }
    targets.into_values().collect()
}

/// The position of the class target of each removed constructor, by its own.
fn constructors_of(targets: &[Target]) -> HashMap<usize, usize> {
    targets
        .iter()
        .enumerate()
        .filter_map(|(at, ctor)| {
            let names: &[&str] = match ctor.family? {
                Family::Python => &["__init__", "__new__"],
                Family::Script => &["constructor"],
                Family::Rust | Family::Go | Family::C | Family::Java => return None,
            };
            let (owner, _) = ctor.qualified.as_deref()?.rsplit_once('.')?;
            let class = targets
                .iter()
                .position(|t| t.class && t.name == owner && t.path == ctor.path)?;
            names.contains(&ctor.name.as_str()).then_some((at, class))
        })
        .collect()
}

/// Whether a call of the constructor makes an object of the class that goes by
/// `names`. `super(..)` and `Base.__init__(self)` set up one that is there, and a
/// class below that has the constructor from it has a name of its own.
fn makes_object(call: &Call, names: &[&str]) -> bool {
    let head = call.evidence.split(['(', '#', '<']).next();
    let made = head.and_then(|head| head.trim_end().rsplit([':', '.', ' ']).next());
    made.is_some_and(|made| names.contains(&made))
}

/// The names (or qualified names) of removed functions that no other symbol of
/// the project has, in the index or in a changed file.
fn unheld(
    conn: &Connection,
    packet: &ImpactPacket,
    gone: &BTreeMap<i64, usize>,
    targets: &[Target],
    column: &str,
) -> Result<HashSet<String>> {
    let by_name = column == "symbol_name";
    let current: HashSet<&str> = packet
        .changes
        .iter()
        .filter_map(|c| c.symbols.as_ref())
        .flatten()
        .filter(|s| s.is_indexed())
        .filter_map(|s| {
            if by_name {
                Some(s.name.as_str())
            } else {
                s.qualified_name.as_deref()
            }
        })
        .collect();
    let wanted: BTreeSet<&str> = targets
        .iter()
        .map(|t| {
            if by_name {
                t.name.as_str()
            } else {
                t.qualified_or_name()
            }
        })
        .collect();

    let mut stmt = conn
        .prepare(&format!(
            "SELECT id FROM project_symbols WHERE {column} = ?1"
        ))
        .into_diagnostic()?;
    let mut free = HashSet::new();
    for name in wanted {
        if current.contains(name) {
            continue;
        }
        let holders = stmt
            .query_map([name], |row| row.get::<_, i64>(0))
            .into_diagnostic()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .into_diagnostic()?;
        if holders.iter().all(|id| gone.contains_key(id)) {
            free.insert(name.to_string());
        }
    }
    Ok(free)
}

/// The current text of the changed files, to drop a caller that an older index
/// still has and that no longer makes the call.
struct CurrentSources<'a> {
    project_root: &'a Path,
    head: Option<&'a str>,
    /// Opened for a range run only.
    repo: Option<gix::Repository>,
    changes: Vec<&'a ChangedFile>,
    /// By the path of the caller; `None` when the file cannot tell.
    read: HashMap<String, Option<(&'a ChangedFile, String)>>,
    /// By path: the code without comments and strings.
    code: HashMap<String, Option<String>>,
    /// What [`Self::still_has`] found, by path, name and visibility.
    has: HashMap<(String, String, bool), bool>,
}

impl<'a> CurrentSources<'a> {
    fn new(project_root: &'a Path, packet: &'a ImpactPacket) -> Self {
        let head = packet.change_basis.head_commit.as_deref();
        Self {
            project_root,
            head,
            repo: head.and_then(|_| crate::git::repo::open_repo(project_root).ok()),
            changes: primary_changes(&packet.changes),
            read: HashMap::new(),
            code: HashMap::new(),
            has: HashMap::new(),
        }
    }

    /// False only when the file of the caller is part of the change and shows
    /// that the caller is gone or no longer has the call.
    fn may_call(&mut self, call: &Call, names: &[&str], owner: Option<&str>) -> bool {
        if !self.read.contains_key(&call.file) {
            let source = self.source(&call.file);
            self.read.insert(call.file.clone(), source);
        }
        let Some(Some((change, text))) = self.read.get(&call.file) else {
            return true;
        };
        // Of any kind: SCIP gives a call outside every function to its class.
        let is_caller =
            |s: &Symbol| s.qualified_name.as_ref().unwrap_or(&s.name) == &call.caller_qualified;
        // Without the caller itself, for example after its type got another
        // name, any function of its name. A test is `tests::render` only as long
        // as there is a `render` outside the tests.
        let bare = call.caller_name.rsplit("::").next();
        let present = change.symbols.iter().flatten().any(is_caller);
        change
            .symbols
            .iter()
            .flatten()
            .filter(|s| {
                is_caller(s)
                    || (!present
                        && Some(s.name.as_str()) == bare
                        && matches!(s.kind, SymbolKind::Function | SymbolKind::Method))
            })
            .any(|s| {
                let span = s.byte_start.zip(s.byte_end).and_then(|(start, end)| {
                    text.get(usize::try_from(start).ok()?..usize::try_from(end).ok()?)
                });
                span.is_none_or(|span| span_holds(span, names, owner))
            })
    }

    /// Whether the changed file at `path` still has `name` from somewhere.
    /// `private` as in [`has_name`].
    fn still_has(&mut self, path: &str, family: Family, name: &str, private: bool) -> bool {
        let key = (path.to_string(), name.to_string(), private);
        if let Some(&found) = self.has.get(&key) {
            return found;
        }
        if !self.code.contains_key(path) {
            let code = self.source(path).and_then(|(change, text)| {
                let facts = languages::syntax_facts(&change.path, &text)?;
                let code = blank_out(&blank_out(&text, &facts.comments), &facts.strings);
                Some(code.replace('\0', " "))
            });
            self.code.insert(path.to_string(), code);
        }
        let found = self
            .code
            .get(path)
            .and_then(Option::as_deref)
            .is_some_and(|code| has_name(family, code, name, private));
        self.has.insert(key, found);
        found
    }

    /// The changed file at `path`, or renamed from it, when what is on disk is
    /// the new side of the change and can be read without syntax errors.
    fn source(&self, path: &str) -> Option<(&'a ChangedFile, String)> {
        let is = |other: &Path| normalize_path(&other.to_string_lossy()) == path;
        let change = self
            .changes
            .iter()
            .find(|c| is(&c.path))
            .or_else(|| {
                self.changes
                    .iter()
                    .find(|c| c.old_path.as_deref().is_some_and(is))
            })
            .copied()?;
        change.symbols.as_ref()?;
        if let Some(head) = self.head
            && !disk_holds(self.repo.as_ref()?, head, self.project_root, &change.path)
        {
            return None;
        }
        // Same read as `analyze_file`, so the byte offsets fit.
        let text = read_to_string_with_encoding(&self.project_root.join(&change.path)).ok()?;
        let facts = languages::syntax_facts(&change.path, &text)?;
        (!facts.has_errors).then_some((change, text))
    }
}

fn has_word(text: &str, word: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    text.match_indices(word).any(|(at, _)| {
        !text[..at].chars().next_back().is_some_and(part)
            && !text[at + word.len()..].chars().next().is_some_and(part)
    })
}

/// Whether a Go file `caller` can see what `path` has: what only a `_test.go`
/// file has is there for tests.
fn go_sees(caller: &str, path: &str) -> bool {
    caller.ends_with("_test.go") || !path.ends_with("_test.go")
}

fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// The positions of the targets of each name.
fn by_name(targets: &[Target]) -> HashMap<&str, Vec<usize>> {
    let mut names: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, target) in targets.iter().enumerate() {
        names.entry(target.name.as_str()).or_default().push(index);
    }
    names
}

/// The name of a removed function, and what the file imports it as.
fn written_as<'a>(bindings: &'a FileBindings, file_id: i64, name: &'a str) -> Vec<&'a str> {
    let aliases = bindings.get(&file_id).into_iter().flatten();
    std::iter::once(name)
        .chain(
            aliases
                .filter(|(_, b)| b.source_path.rsplit([':', '.', '#']).next() == Some(name))
                .map(|(alias, _)| alias.as_str()),
        )
        .collect()
}

/// The type of a removed method, when the call was written with it.
fn written_owner<'t>(call: &Call, target: &'t Target) -> Option<&'t str> {
    let owner = target.owner()?;
    let written = normalize_callee_name(&call.written);
    // A bound call has no written name; its evidence has.
    let named = written.rsplit('.').nth(1) == Some(owner)
        || call.evidence.split_once(':').is_some_and(|(_, text)| {
            has_word(
                &normalize_callee_name(text),
                &format!("{owner}.{}", target.name),
            )
        });
    named.then_some(owner)
}

/// Whether the text of a caller still has the call.
fn span_holds(span: &str, names: &[&str], owner: Option<&str>) -> bool {
    // Inside the type itself the call can now be written with `Self`.
    names.iter().any(|name| has_word(span, name))
        && owner.is_none_or(|owner| has_word(span, owner) || has_word(span, "Self"))
}

/// The path that a Rust method chain starts with, as `a::T::new` of
/// `a::T::new().x()`; empty when it starts with a value.
fn chain_start(evidence: &str) -> Vec<String> {
    let Some((head, _)) = evidence
        .strip_prefix("method_call:")
        .and_then(|text| text.split_once('('))
    else {
        return Vec::new();
    };
    let mut depth = 0usize;
    let mut plain = String::new();
    for c in head.chars() {
        match c {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            c if depth == 0 && !c.is_whitespace() => plain.push(c),
            _ => {}
        }
    }
    let parts: Vec<String> = plain
        .split("::")
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect();
    // A receiver that is a value leaves a `.` in a part.
    let path = parts.len() >= 2
        && parts
            .iter()
            .all(|part| part.chars().all(|c| c.is_alphanumeric() || c == '_'));
    if path { parts } else { Vec::new() }
}

/// The Rust path `qualifier::name`, read through the `use` of its first part.
fn rust_target(
    imports: &ImportIndex,
    bindings: &FileBindings,
    file_id: i64,
    qualifier: &[&str],
    name: &str,
) -> PathTarget {
    let Some(&first) = qualifier.first() else {
        return PathTarget::Unknown;
    };
    let binding = bindings.get(&file_id).and_then(|b| b.get(first));
    let mut parts = qualifier.to_vec();
    parts.push(name);
    if let Some(binding) = binding
        && binding.binding_kind == "use"
        && let Some(start) = parts.first_mut()
    {
        *start = binding.source_path.trim_end_matches("::self");
    }
    let path = parts.join("::");
    match imports.rust_path(file_id, &path, bindings) {
        // A child module of this file.
        PathTarget::Unknown
            if binding.is_none() && !matches!(first, "crate" | "self" | "super") =>
        {
            imports.rust_path(file_id, &format!("self::{path}"), bindings)
        }
        other => other,
    }
}

/// Whether a method chain that starts as `chain` is of an outside crate, so
/// that a link to a method of this project is wrong. `Arc::new(x).m()` of the
/// standard library can reach one.
fn of_another_crate(
    imports: &ImportIndex,
    bindings: &FileBindings,
    file_id: i64,
    chain: &[String],
) -> bool {
    let Some((last, qualifier)) = chain.split_last() else {
        return false;
    };
    let qualifier: Vec<&str> = qualifier.iter().map(String::as_str).collect();
    let Some(&first) = qualifier.first() else {
        return false;
    };
    let root = bindings
        .get(&file_id)
        .and_then(|b| b.get(first))
        .filter(|b| b.binding_kind == "use")
        .and_then(|b| b.source_path.split("::").find(|part| !part.is_empty()))
        .unwrap_or(first);
    !matches!(root, "std" | "core" | "alloc")
        && matches!(
            rust_target(imports, bindings, file_id, &qualifier, last),
            PathTarget::External
        )
}

/// The chain of a Rust method call.
fn method_chain(call: &Call) -> Vec<String> {
    if call.kind == "METHOD_CALL" && file_family(&call.file) == Some(Family::Rust) {
        chain_start(&call.evidence)
    } else {
        Vec::new()
    }
}

/// Whether the file `caller` sees names of `file` that are not exported.
fn sees_private(family: Family, caller: &str, file: &str) -> bool {
    match family {
        Family::Rust => {
            let (folder, own) = file.rsplit_once('/').unwrap_or(("", file));
            // Where the submodules of the file are.
            let below = match own {
                "mod.rs" | "lib.rs" | "main.rs" if folder.is_empty() => String::new(),
                "mod.rs" | "lib.rs" | "main.rs" => format!("{folder}/"),
                _ => format!("{}/", file.trim_end_matches(".rs")),
            };
            caller == file || caller.starts_with(&below)
        }
        Family::Python => true,
        Family::Script | Family::Go | Family::C | Family::Java => caller == file,
    }
}

/// Every whole word `word` of `code`, as the text in front of it and the text
/// that follows. With `top`, only those outside all braces.
fn words<'t>(code: &'t str, word: &str, top: Option<&[bool]>) -> Vec<(&'t str, &'t str)> {
    let part = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    code.match_indices(word)
        .filter(|(at, _)| top.is_none_or(|top| top.get(*at) == Some(&true)))
        .map(|(at, _)| (&code[..at], &code[at + word.len()..]))
        .filter(|(front, rest)| {
            !front.chars().next_back().is_some_and(part) && !rest.chars().next().is_some_and(part)
        })
        .map(|(front, rest)| (front.trim_end(), rest.trim_start()))
        .collect()
}

/// Whether Rust code in front of an item says `pub` or `pub(..)`.
fn is_pub(front: &str) -> bool {
    let front = match front.strip_suffix(')') {
        Some(scoped) => scoped.rfind('(').map_or("", |at| scoped[..at].trim_end()),
        None => front,
    };
    front
        .strip_suffix("pub")
        .is_some_and(|rest| !rest.ends_with(|c: char| c.is_alphanumeric() || c == '_'))
}

/// Whether a file with this code, without comments and strings, still has
/// `name` from somewhere: a star that passes names on, an import of it or a
/// value. Without `private`, only what other files can see counts (Python has
/// no such difference).
fn has_name(family: Family, code: &str, name: &str, private: bool) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let starts = |text: &str| {
        text.strip_prefix(name)
            .is_some_and(|tail| !tail.starts_with(part))
    };
    // Whether a list of imports gives the name, as `a::name` or `x as name`.
    let gives = |list: &str| {
        list.split([',', '{', '}']).any(|item| {
            item.split_whitespace()
                .next_back()
                .is_some_and(|last| last.rsplit("::").next() == Some(name))
        })
    };
    // By byte: whether it is outside all braces.
    let mut depth = 0i32;
    let top: Vec<bool> = code
        .bytes()
        .map(|byte| {
            depth += i32::from(byte == b'{') - i32::from(byte == b'}');
            depth <= 0
        })
        .collect();
    let top = Some(top.as_slice());
    match family {
        Family::Rust => {
            ["const", "static", "struct"].iter().any(|word| {
                words(code, word, top)
                    .iter()
                    .any(|&(front, rest)| (private || is_pub(front)) && starts(rest))
            }) || words(code, "use", top).iter().any(|&(front, rest)| {
                let path = rest.split(';').next().unwrap_or_default();
                let public = is_pub(front);
                // A private `use ..::*` does not count.
                (public && path.contains('*')) || ((private || public) && gives(path))
            })
        }
        Family::Script => {
            ["const", "let", "var", "class"].iter().any(|word| {
                words(code, word, top)
                    .iter()
                    .any(|&(front, rest)| (private || front.ends_with("export")) && starts(rest))
            }) || ["import", "export"].iter().any(|&word| {
                (private || word == "export")
                    && words(code, word, top).iter().any(|&(_, rest)| {
                        let rest = rest.strip_prefix("type ").map_or(rest, str::trim_start);
                        if let Some(star) = rest.strip_prefix('*') {
                            // `* as ns` gives out the namespace only.
                            return word == "export" && !star.trim_start().starts_with("as");
                        }
                        // What is in front of the braces: a default import.
                        let end = rest
                            .find(|c: char| !(part(c) || c.is_whitespace() || c == ','))
                            .unwrap_or(rest.len());
                        let (head, tail) = rest.split_at(end);
                        let mut names = head.split_whitespace();
                        let default = word == "import"
                            && names.next().map(|n| n.trim_end_matches(',')) == Some(name)
                            && (head.contains(',') || names.next() == Some("from"));
                        // The braces of a class or an interface are no list.
                        default
                            || (word == "import" || head.trim().is_empty())
                                && tail
                                    .strip_prefix('{')
                                    .and_then(|list| list.split_once('}'))
                                    .is_some_and(|(list, _)| gives(list))
                    })
            })
        }
        Family::Python => {
            words(code, "import", None).iter().any(|&(_, rest)| {
                let list = match rest.strip_prefix('(') {
                    Some(list) => list.split(')').next(),
                    None => rest.lines().next(),
                }
                .unwrap_or_default();
                list.trim_start().starts_with('*') || gives(list)
            }) || code.lines().any(|line| {
                let assigned = line.strip_prefix(name).is_some_and(|rest| {
                    rest.trim_start()
                        .strip_prefix('=')
                        .is_some_and(|value| !value.starts_with('='))
                });
                assigned
                    || line
                        .strip_prefix("class ")
                        .is_some_and(|rest| starts(rest.trim_start()))
            })
        }
        Family::Go | Family::C | Family::Java => false,
    }
}

/// Says which removed function a call without a target means.
struct Finder<'a> {
    /// Where the Go imports of a caller are read.
    root: &'a Path,
    targets: &'a [Target],
    by_name: HashMap<&'a str, Vec<usize>>,
    imports: ImportIndex,
    bindings: FileBindings,
    unique_names: HashSet<String>,
    unique_qualified: HashSet<String>,
}

impl Finder<'_> {
    /// One of several methods that only the name found, such as a removed trait
    /// method and its implementations.
    fn one_method(&self, mut found: Vec<usize>) -> Vec<usize> {
        if found
            .iter()
            .all(|&index| self.targets.get(index).is_some_and(|t| t.method))
        {
            found.truncate(1);
        }
        found
    }

    /// `None` when the call names no removed function, or more than one.
    fn target_of(&self, call: &Call) -> Option<usize> {
        let family = file_family(&call.file)?;
        let written = normalize_callee_name(&call.written);
        let segments: Vec<&str> = written.split('.').collect();
        let mut found = match segments.split_last()? {
            (name, []) => self.plain(call, family, name),
            (name, qualifier) => self.qualified(call, family, qualifier, name),
        };
        found.sort_unstable();
        found.dedup();
        match found.as_slice() {
            [one] => Some(*one),
            _ => None,
        }
    }

    /// The removed, not moved, functions and classes of this name and language
    /// that `keep` accepts.
    fn named(&self, family: Family, name: &str, keep: impl Fn(&Target) -> bool) -> Vec<usize> {
        self.left(family, name, |t| !t.moved && keep(t))
    }

    /// As [`Self::named`], with the moved ones.
    fn left(&self, family: Family, name: &str, keep: impl Fn(&Target) -> bool) -> Vec<usize> {
        self.by_name
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&index| {
                self.targets
                    .get(index)
                    .is_some_and(|t| t.family == Some(family) && (!t.held || t.class) && keep(t))
            })
            .collect()
    }

    /// The free functions and the classes `name` that one of `files` lost.
    fn in_files(&self, family: Family, name: &str, files: &[i64]) -> Vec<usize> {
        self.left(family, name, |t| {
            !t.method && t.files.iter().any(|id| files.contains(id))
        })
    }

    /// The imports of the Go file of `call` that `x` can be, each with its
    /// folder of the project; for `None`, the dot imports.
    fn go_imports(&self, call: &Call, x: Option<&str>) -> Vec<Option<String>> {
        let names = read_to_string_with_encoding(&self.root.join(&call.file))
            .ok()
            .and_then(|text| GoNames::read(&text).ok());
        let Some(names) = names else {
            return Vec::new();
        };
        let found = |path: &str, x: &str, aliased| {
            go_package_folder(&self.imports, &call.file, path, x, aliased)
        };
        match x {
            // The name stored with its package is no local one.
            Some(x) => names
                .imports_of(x, usize::MAX)
                .into_iter()
                .filter_map(|import| found(&import.path, x, import.alias.is_some()))
                .collect(),
            None => names
                .dot_imports()
                .filter_map(|path| found(path, ".", true))
                .collect(),
        }
    }

    /// `name(..)`, or a Rust, Go or C++ method call, which has no receiver.
    fn plain(&self, call: &Call, family: Family, name: &str) -> Vec<usize> {
        let file_bindings = self.bindings.get(&call.file_id);
        // An import says which function the name means, also under an alias.
        if let Some(binding) = file_bindings.and_then(|b| b.get(name)) {
            let source = binding.source_path.as_str();
            match (family, binding.binding_kind.as_str()) {
                (Family::Rust, "use") => {
                    return match self.imports.rust_path(call.file_id, source, &self.bindings) {
                        PathTarget::Files { name, files } => self.in_files(family, &name, &files),
                        PathTarget::Unknown | PathTarget::External => Vec::new(),
                    };
                }
                (Family::Script, "import") => {
                    return source
                        .split_once('#')
                        .map_or_else(Vec::new, |(module, name)| {
                            let files = self.imports.script_files(call.file_id, module);
                            self.in_files(family, name, &files)
                        });
                }
                // `const name = require('./a')`
                (Family::Script, ASSIGNED) => {
                    let (module, name) = source.split_once('#').unwrap_or((source, name));
                    let files = self.imports.script_files(call.file_id, module);
                    return self.in_files(family, name, &files);
                }
                (Family::Python, "from_import" | ASSIGNED) => {
                    return source
                        .rsplit_once('.')
                        .map_or_else(Vec::new, |(module, name)| {
                            let files = self.imports.python_files(call.file_id, module);
                            self.in_files(family, name, &files)
                        });
                }
                _ => {}
            }
        }

        let method_call = call.kind == "METHOD_CALL";
        // A script stores `new Kit()` as a method call.
        let made = call.evidence.starts_with("new_expr:");
        // A plain Go call stays in its folder, or takes a dot import (0863).
        if family == Family::Go && !method_call {
            if !self.by_name.contains_key(name) {
                return Vec::new();
            }
            let dots = self.go_imports(call, None);
            return self.named(family, name, |t| {
                let folder = folder_of(&t.path);
                !t.method
                    && go_sees(&call.file, &t.path)
                    && (folder == folder_of(&call.file)
                        || dots.iter().flatten().any(|dot| dot == folder))
            });
        }

        if !self.unique_names.contains(name) || is_std_method(name) {
            return Vec::new();
        }
        let glob = file_bindings.is_some_and(|b| b.contains_key("*"));

        // A chain that starts at a path says which type it goes on with.
        let start = if family == Family::Rust && method_call {
            chain_start(&call.evidence)
        } else {
            Vec::new()
        };
        let mut owner = None;
        if let Some((last, qualifier)) = start.split_last() {
            let qualifier: Vec<&str> = qualifier.iter().map(String::as_str).collect();
            if matches!(
                rust_target(
                    &self.imports,
                    &self.bindings,
                    call.file_id,
                    &qualifier,
                    last
                ),
                PathTarget::External
            ) {
                return Vec::new();
            }
            owner = qualifier
                .last()
                .copied()
                .filter(|part| part.starts_with(char::is_uppercase));
            if owner == Some("Self") {
                owner = call
                    .caller_qualified
                    .rsplit_once('.')
                    .and_then(|(own, _)| own.rsplit('.').next());
            }
        }

        let found = self.named(family, name, |t| match family {
            Family::Rust if method_call => {
                t.method && owner.is_none_or(|owner| t.owner() == Some(owner))
            }
            // Without an import a plain call stays in its file.
            Family::Rust => !t.method && (glob || t.files.contains(&call.file_id)),
            // As in Rust: a parameter or a local can have the name.
            Family::Script | Family::Python => {
                !t.method
                    && (!method_call || (t.class && made))
                    && (glob || t.files.contains(&call.file_id))
            }
            Family::Go => {
                t.method
                    && go_sees(&call.file, &t.path)
                    && (name.starts_with(char::is_uppercase)
                        || folder_of(&t.path) == folder_of(&call.file))
            }
            Family::C => t.method || !method_call,
            Family::Java => true,
        });
        if owner.is_none() {
            self.one_method(found)
        } else {
            found
        }
    }

    /// `a.b.name(..)`, `a::b::name(..)` or `receiver.name(..)`.
    fn qualified(&self, call: &Call, family: Family, qualifier: &[&str], name: &str) -> Vec<usize> {
        // Most calls name no removed function.
        if !self.by_name.contains_key(name) {
            return Vec::new();
        }
        let Some(&first) = qualifier.first() else {
            return Vec::new();
        };

        // The type of the caller itself. Rust `self.` is a module.
        let own_type = match family {
            Family::Rust => first == "Self",
            _ => matches!(first, "self" | "this" | "cls"),
        };
        if own_type && qualifier.len() == 1 {
            let Some((owner, _)) = call.caller_qualified.rsplit_once('.') else {
                return Vec::new();
            };
            let wanted = format!("{owner}.{name}");
            return self.named(family, name, |t| {
                t.qualified.as_deref() == Some(wanted.as_str()) && t.files.contains(&call.file_id)
            });
        }

        let binding = self.bindings.get(&call.file_id).and_then(|b| b.get(first));
        let mut outside = false;
        let files = match family {
            Family::Rust => {
                match rust_target(&self.imports, &self.bindings, call.file_id, qualifier, name) {
                    PathTarget::Files { files, .. } => files,
                    PathTarget::External => return Vec::new(),
                    PathTarget::Unknown => Vec::new(),
                }
            }
            Family::Script => match binding {
                Some(b) if b.binding_kind.starts_with("import") => {
                    let module = b.source_path.split('#').next().unwrap_or_default();
                    let files = self.imports.script_files(call.file_id, module);
                    outside = files.is_empty();
                    // Only `import * as ns` makes `ns.name` a function of the file.
                    if b.binding_kind == "import_namespace" && qualifier.len() == 1 {
                        files
                    } else {
                        Vec::new()
                    }
                }
                _ => Vec::new(),
            },
            Family::Python => self.python_module(call.file_id, qualifier),
            Family::Go | Family::C | Family::Java => Vec::new(),
        };
        let mut found = self.in_files(family, name, &files);

        // `x.name` of a Go import: a function that left that folder. A Go call
        // is stored with a `.` only for a package, so it is no method of a type.
        if family == Family::Go
            && let [x] = qualifier
        {
            outside = true;
            let imports = self.go_imports(call, Some(x));
            if let [Some(folder)] = imports.as_slice() {
                found.extend(self.left(family, name, |t| {
                    !t.method
                        && folder_of(&t.path) == folder
                        && (!t.moved || folder_of(&t.new_path) != folder)
                        && !t.path.ends_with("_test.go")
                }));
            }
        }

        // The type of a method, unless it is one of a package.
        if !outside {
            found.extend(self.named(family, name, |t| {
                t.method
                    && t.owner().is_some()
                    && t.owner() == qualifier.last().copied()
                    && self.unique_qualified.contains(t.qualified_or_name())
            }));
        }

        // Any other receiver: only the name is known.
        let receiver = matches!(family, Family::Script | Family::Python | Family::Java);
        if found.is_empty()
            && receiver
            && binding.is_none_or(|b| b.binding_kind == ASSIGNED)
            && self.unique_names.contains(name)
            && !is_std_method(name)
        {
            found = self.one_method(self.named(family, name, |t| t.method));
        }
        found
    }

    /// The files of the module that `qualifier` names in a Python file.
    fn python_module(&self, file_id: i64, qualifier: &[&str]) -> Vec<i64> {
        let Some(bindings) = self.bindings.get(&file_id) else {
            return Vec::new();
        };
        // `import a.b` binds `b` and is written `a.b.name`.
        let written = qualifier.join(".");
        if bindings
            .values()
            .any(|b| b.binding_kind == "import" && b.source_path == written)
        {
            return self.imports.python_files(file_id, &written);
        }
        let Some((first, rest)) = qualifier.split_first() else {
            return Vec::new();
        };
        let Some(binding) = bindings.get(*first) else {
            return Vec::new();
        };
        if !matches!(binding.binding_kind.as_str(), "import" | "from_import") {
            return Vec::new();
        }
        // `from . import a` is stored as `..a`.
        let mut module = match binding.source_path.rsplit_once('.') {
            Some((dots, name)) if !dots.is_empty() && dots.chars().all(|c| c == '.') => {
                format!("{dots}{name}")
            }
            _ => binding.source_path.clone(),
        };
        for part in rest {
            module.push('.');
            module.push_str(part);
        }
        self.imports.python_files(file_id, &module)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(name: &str, qualified: Option<&str>) -> Target {
        Target {
            path: "src/a.rs".to_string(),
            new_path: "src/a.rs".to_string(),
            name: name.to_string(),
            qualified: qualified.map(str::to_string),
            method: qualified.is_some(),
            class: false,
            test: false,
            moved: false,
            held: false,
            family: Some(Family::Rust),
            files: vec![1],
        }
    }

    fn call(file_id: i64, written: &str, kind: &str) -> Call {
        Call {
            caller_id: 7,
            caller_name: "run".to_string(),
            caller_qualified: "T.run".to_string(),
            file_id,
            file: "src/user.rs".to_string(),
            written: written.to_string(),
            kind: kind.to_string(),
            status: "UNRESOLVED".to_string(),
            evidence: String::new(),
            confidence: 1.0,
            line: None,
        }
    }

    #[test]
    fn a_go_product_file_does_not_call_what_only_a_test_file_had() {
        let go = |path: &str, qualified: Option<&str>| Target {
            path: path.to_string(),
            new_path: path.to_string(),
            family: Some(Family::Go),
            ..target("helper", qualified)
        };
        for (kind, qualified) in [("DIRECT", None), ("METHOD_CALL", Some("T.helper"))] {
            let from = |file: &str| Call {
                file: file.to_string(),
                ..call(2, "helper", kind)
            };
            let targets = [go("pkg/a_test.go", qualified)];
            let tests = finder(&targets, &["helper"]);
            assert_eq!(tests.target_of(&from("pkg/b.go")), None, "{kind}");
            assert_eq!(tests.target_of(&from("pkg/b_test.go")), Some(0), "{kind}");
            let targets = [go("pkg/a.go", qualified)];
            let product = finder(&targets, &["helper"]);
            assert_eq!(product.target_of(&from("pkg/b.go")), Some(0), "{kind}");
        }
    }

    fn finder<'a>(targets: &'a [Target], unique: &[&str]) -> Finder<'a> {
        let unique: HashSet<String> = unique.iter().map(|name| (*name).to_string()).collect();
        Finder {
            root: Path::new("no-such-root"),
            targets,
            by_name: by_name(targets),
            imports: ImportIndex::default(),
            bindings: FileBindings::default(),
            unique_names: unique.clone(),
            unique_qualified: unique,
        }
    }

    #[test]
    fn a_bare_call_needs_a_name_of_its_own_that_std_does_not_have() {
        let targets = [target("helper", None), target("len", Some("T.len"))];
        let unique = finder(&targets, &["helper", "len"]);
        assert_eq!(unique.target_of(&call(1, "helper", "DIRECT")), Some(0));
        // Another file cannot reach it without an import.
        assert_eq!(unique.target_of(&call(2, "helper", "DIRECT")), None);
        assert_eq!(unique.target_of(&call(1, "helper", "METHOD_CALL")), None);
        assert_eq!(unique.target_of(&call(2, "len", "METHOD_CALL")), None);
        let namesake = finder(&targets, &[]);
        assert_eq!(namesake.target_of(&call(1, "helper", "DIRECT")), None);
    }

    #[test]
    fn who_makes_a_class_is_found_also_when_its_row_is_held() {
        for (family, file, kind, evidence) in [
            (Family::Python, "src/user.py", "DIRECT", "call_expr:Order()"),
            (
                Family::Script,
                "src/user.ts",
                "METHOD_CALL",
                "new_expr:new Order()",
            ),
        ] {
            let class = || Target {
                family: Some(family),
                class: true,
                held: true,
                ..target("Order", None)
            };
            let made = |file_id| Call {
                file: file.to_string(),
                evidence: evidence.to_string(),
                ..call(file_id, "Order", kind)
            };
            let targets = [class()];
            let unique = finder(&targets, &["Order"]);
            assert_eq!(unique.target_of(&made(1)), Some(0), "{file}");
            assert_eq!(unique.target_of(&made(2)), None, "{file}");
            // A function with a row has its calls bound to it.
            let targets = [Target {
                class: false,
                ..class()
            }];
            let function = finder(&targets, &["Order"]);
            assert_eq!(function.target_of(&made(1)), None, "{file}");
        }
    }

    #[test]
    fn a_removed_constructor_is_told_as_its_class() {
        let python = |name: &str, qualified: Option<&str>| Target {
            family: Some(Family::Python),
            class: qualified.is_none(),
            ..target(name, qualified)
        };
        let targets = [
            python("__init__", Some("Order.__init__")),
            python("total", Some("Order.total")),
            python("Order", None),
            python("__init__", Some("Kept.__init__")),
            python("__new__", Some("Order.__new__")),
        ];
        assert_eq!(constructors_of(&targets), HashMap::from([(0, 2), (4, 2)]));

        let bound = |evidence: &str| Call {
            evidence: evidence.to_string(),
            ..call(1, "", "DIRECT")
        };
        let names = ["Order", "Renamed"];
        for evidence in [
            "call_expr:Order()",
            "call_expr:Renamed()",
            "method_call:m.Order()",
            "new_expr:new m.Order()",
            "new_expr:new Order<string>()",
        ] {
            assert!(makes_object(&bound(evidence), &names), "{evidence}");
        }
        for evidence in [
            "method_call:super().__init__()",
            "method_call:Order.__init__(self)",
            "dynamic:super",
            "call_expr:SmallOrder()",
            "new_expr:new m.Small()",
        ] {
            assert!(!makes_object(&bound(evidence), &names), "{evidence}");
        }
    }

    #[test]
    fn a_bare_python_or_script_call_stays_in_its_file_without_a_star_import() {
        for (family, file) in [
            (Family::Python, "src/user.py"),
            (Family::Script, "src/user.ts"),
        ] {
            let mut targets = [target("callback", None)];
            targets[0].family = Some(family);
            let mut unique = finder(&targets, &["callback"]);
            let call_in = |file_id| Call {
                file: file.to_string(),
                ..call(file_id, "callback", "DIRECT")
            };
            assert_eq!(unique.target_of(&call_in(1)), Some(0), "{file}");
            assert_eq!(unique.target_of(&call_in(2)), None, "{file}");
            let star = crate::index::bindings::BindingInfo {
                source_path: "a.*".to_string(),
                binding_kind: "from_import_wildcard".to_string(),
                is_enumerable: false,
                is_local: false,
            };
            unique
                .bindings
                .insert(2, HashMap::from([("*".to_string(), star)]));
            assert_eq!(unique.target_of(&call_in(2)), Some(0), "{file}");
        }
    }

    #[test]
    fn a_method_chain_that_starts_at_another_type_or_crate_is_not_matched() {
        let targets = [target("settle", Some("T.settle"))];
        let unique = finder(&targets, &["settle"]);
        let chain = |text: &str| {
            unique.target_of(&Call {
                evidence: format!("method_call:{text}"),
                ..call(2, "settle", "METHOD_CALL")
            })
        };
        assert_eq!(chain("x.settle()"), Some(0));
        assert_eq!(chain("T::new()\n    .settle(1)"), Some(0));
        assert_eq!(chain("OpenHow::new()\n    .flags(1)\n    .settle(2)"), None);
        assert_eq!(chain("Other::<u8>::new().settle()"), None);
        assert_eq!(chain("std::env::var(\"a\").settle()"), None);
    }

    #[test]
    fn a_call_written_with_its_type_needs_the_type_in_the_caller() {
        let method = target("new", Some("EmbedSemaphore.new"));
        let bound = Call {
            evidence: "call_expr:EmbedSemaphore::new".to_string(),
            ..call(1, "", "DIRECT")
        };
        let owner = written_owner(&bound, &method);
        assert_eq!(owner, Some("EmbedSemaphore"));
        assert_eq!(
            written_owner(&call(1, "EmbedSemaphore::new", "DIRECT"), &method),
            owner
        );
        assert_eq!(
            written_owner(&call(1, "Self::new", "DIRECT"), &method),
            None
        );
        assert!(span_holds("EmbedSemaphore::new(1)", &["new"], owner));
        assert!(span_holds("Self::new(1)", &["new"], owner));
        assert!(!span_holds("Vec::new()", &["new"], owner));
    }

    #[test]
    fn a_bound_chain_is_dropped_only_for_an_outside_crate() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[dependencies]\noutside = \"1\"\n",
        )
        .unwrap();
        let imports = ImportIndex::new(dir.path(), [(1, "src/user.rs")]);
        let outside = |text: &str| {
            let chain = chain_start(&format!("method_call:{text}"));
            of_another_crate(&imports, &FileBindings::default(), 1, &chain)
        };
        assert!(outside("outside::How::new().resolve(1)"));
        assert!(!outside("std::sync::Arc::new(x).resolve()"));
        assert!(!outside("Cli::parse().command.resolve()"));
        assert!(!outside("x.resolve()"));
    }

    #[test]
    fn files_that_still_have_a_name() {
        let cases: [(Family, &[&str], &[&str]); 3] = [
            (
                Family::Rust,
                &[
                    "pub use other::path::*",
                    "pub(crate) use {\n    a::*,\n    b,\n}",
                    "use crate::b::f",
                    "pub use b::{g, f}",
                    "use b::g as f",
                    "pub const f: fn() = g",
                    "static f: u8 = 0",
                    "struct f(u8)",
                ],
                &[
                    "use super::*",
                    "pub fn g() {}\nuse super::*",
                    "use b::f as g",
                    "use b::{f as g, h}",
                    "use b::f_two",
                    "fn g() { f() }",
                ],
            ),
            (
                Family::Script,
                &[
                    "export * from",
                    "export { f, g } from",
                    "export { g as f }",
                    "import { f } from",
                    "import f from",
                    "import d, { f } from",
                    "export const f = () => 1",
                    "class f {}",
                ],
                &[
                    "export { g } from",
                    "export * as ns from",
                    "import { f as g } from",
                    "export function g() { f() }",
                ],
            ),
            (
                Family::Python,
                &[
                    "from other import *",
                    "from b import f",
                    "from b import (\n    g,\n    f,\n)",
                    "import x as f",
                    "f = g",
                    "class f(Base):",
                ],
                &[
                    "from b import f as g",
                    "    f = 1",
                    "f == 1",
                    "def g():\n    f()",
                ],
            ),
        ];
        for (family, with, without) in cases {
            for code in with {
                assert!(has_name(family, code, "f", true), "{code}");
            }
            for code in without {
                assert!(!has_name(family, code, "f", true), "{code}");
            }
        }
    }

    #[test]
    fn other_files_see_only_what_is_exported() {
        for (family, code) in [
            (Family::Rust, "pub use b::f;"),
            (Family::Rust, "pub(in crate::a) use b::{g, f};"),
            (Family::Rust, "pub const f: u8 = 0;"),
            (Family::Script, "export const f = g"),
            (Family::Script, "export { g as f }"),
            (Family::Script, "export * from"),
            (Family::Python, "from b import f"),
        ] {
            assert!(has_name(family, code, "f", false), "{code}");
        }
        for (family, code) in [
            (Family::Rust, "use b::f;"),
            (Family::Rust, "const f: u8 = 0;"),
            (Family::Script, "import { f } from"),
            (Family::Script, "const f = g"),
            (Family::Script, "export default class f {}"),
            (Family::Script, "export class C { g, f }"),
        ] {
            assert!(!has_name(family, code, "f", false), "{code}");
        }
    }

    #[test]
    fn what_is_inside_braces_hides_nobody() {
        for (family, code) in [
            (Family::Rust, "mod tests {\n    use b::f;\n}"),
            (
                Family::Rust,
                "fn g() {\n    use b::f;\n    const f: u8 = 0;\n}",
            ),
            (Family::Script, "function g() {\n  const f = 1\n}"),
        ] {
            assert!(!has_name(family, code, "f", true), "{code}");
        }
    }

    #[test]
    fn private_names_are_seen_in_the_file_and_its_submodules() {
        let rust = |caller, file| sees_private(Family::Rust, caller, file);
        assert!(rust("src/a.rs", "src/a.rs"));
        assert!(rust("src/a/child.rs", "src/a.rs"));
        assert!(rust("src/a/child.rs", "src/a/mod.rs"));
        assert!(rust("src/user.rs", "src/lib.rs"));
        assert!(!rust("src/user.rs", "src/a.rs"));
        assert!(!sees_private(Family::Script, "web/b.ts", "web/a.ts"));
    }

    #[test]
    fn methods_that_only_the_name_tells_apart_count_once() {
        let methods = [
            target("settle", Some("Tr.settle")),
            target("settle", Some("X.settle")),
        ];
        let unique = finder(&methods, &["settle"]);
        assert_eq!(unique.target_of(&call(2, "settle", "METHOD_CALL")), Some(0));
        let twins = [
            target("settle", Some("T.settle")),
            target("settle", Some("T.settle")),
        ];
        let unique = finder(&twins, &["T.settle"]);
        assert_eq!(unique.target_of(&call(2, "T::settle", "DIRECT")), None);
    }

    #[test]
    fn a_method_is_named_by_its_type() {
        let targets = [target("stop", Some("T.stop"))];
        let unique = finder(&targets, &["T.stop"]);
        for written in ["T::stop", "crate::a::T::stop", "Self::stop"] {
            let found = unique.target_of(&call(1, written, "DIRECT"));
            assert_eq!(found, Some(0), "{written}");
        }
        assert_eq!(unique.target_of(&call(2, "Other::stop", "DIRECT")), None);
        let namesake = finder(&targets, &[]);
        assert_eq!(namesake.target_of(&call(2, "T::stop", "DIRECT")), None);
    }
}
