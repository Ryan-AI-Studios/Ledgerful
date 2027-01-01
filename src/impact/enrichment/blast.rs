//! Bounded structural blast radius over SQLite `structural_edges`.
//!
//! Depth-1 default; hop N+1 only from nodes reached via high-confidence discovery
//! edges (RESOLVED or evidence `scip:`), along high-confidence expansion edges.
//! Seed join is always bound to a changed file — never bare name, and never
//! qualified_name alone: it has no file in it, so files can share one.

use crate::impact::enrichment::edge_confidence::{
    EdgeConfidenceSummary, confidence_class, is_high_confidence as edge_is_high_confidence,
};
use crate::impact::enrichment::removed_callers::{REMOVED_EVIDENCE, RemovedCallers};
use crate::impact::packet::{
    BlastEdge, BlastRadius, ChangedFile, CoveringTest, ImpactPacket, OutsideUse,
    StructuralCoupling, SymbolChange, TestCoverage, primary_changes,
};
use crate::index::graph_commit::CallerFiles;
use crate::index::resolve::{Family, c_definitions, file_family};
use crate::index::symbols::{META_IN_TESTS, Symbol};
use crate::index::unnamed_tests;
use crate::platform::process_policy::{ProcessPolicy, check_policy};
use miette::{IntoDiagnostic, Result};
use rusqlite::{Connection, params_from_iter};
use std::collections::{BTreeMap, BTreeSet, HashMap, btree_map};
use std::path::{Path, PathBuf};

/// High-confidence edge: non-null callee is assumed by caller; status/evidence rule.
/// Thin wrapper over the shared classifier (0117).
pub use super::edge_confidence::is_high_confidence;

/// A seed symbol bound to the index (never bare-name alone).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seed {
    pub symbol_id: i64,
    pub name: String,
    pub file_path: String,
    pub qualified_name: Option<String>,
    /// How the symbol changed; `None` when that is not known. A class counts as
    /// unchanged when only functions inside differ.
    pub change: Option<SymbolChange>,
}

impl Seed {
    fn is_unchanged(&self) -> bool {
        self.change == Some(SymbolChange::Unchanged)
    }
}

/// Caps for blast traversal.
#[derive(Debug, Clone, Copy)]
pub struct BlastCaps {
    pub fanout_per_hop: usize,
    pub total_edges: usize,
}

impl Default for BlastCaps {
    fn default() -> Self {
        Self {
            fanout_per_hop: 50,
            total_edges: 200,
        }
    }
}

/// How empty-edge blast notes observe optional SCIP indexers.
///
/// `fixed` stays inside unit tests. Production passes `live`, or `silent` where
/// the notes are not shown.
#[derive(Debug, Clone)]
pub struct BlastAugment {
    mode: BlastAugmentMode,
}

#[derive(Debug, Clone)]
enum BlastAugmentMode {
    Silent,
    Fixed(Vec<FixedProbe>),
    Live(ProcessPolicy),
}

#[derive(Debug, Clone)]
struct FixedProbe {
    exe: String,
    capable: bool,
    policy_allows: bool,
}

impl BlastAugment {
    /// Add no capability sentences.
    pub fn silent() -> Self {
        Self {
            mode: BlastAugmentMode::Silent,
        }
    }

    /// `(exe, capable, policy_allows)`. A missing exe is not capable.
    /// Does not call `is_capable`.
    pub fn fixed(answers: &[(&str, bool, bool)]) -> Self {
        Self {
            mode: BlastAugmentMode::Fixed(
                answers
                    .iter()
                    .map(|(exe, capable, policy_allows)| FixedProbe {
                        exe: (*exe).to_string(),
                        capable: *capable,
                        policy_allows: *policy_allows,
                    })
                    .collect(),
            ),
        }
    }

    /// Production probe. `is_capable` then `check_policy` for each wired exe.
    pub fn live(policy: ProcessPolicy) -> Self {
        Self {
            mode: BlastAugmentMode::Live(policy),
        }
    }

    fn capability_note(&self, label: &str, exe: &str) -> Option<String> {
        match &self.mode {
            BlastAugmentMode::Silent => None,
            BlastAugmentMode::Fixed(answers) => {
                let answer = answers.iter().find(|probe| probe.exe == exe);
                Some(match answer {
                    Some(probe) if probe.capable && probe.policy_allows => opt_in_sentence(label),
                    Some(probe) if probe.capable => policy_blocked_sentence(exe),
                    _ => unavailable_sentence(label, exe),
                })
            }
            BlastAugmentMode::Live(policy) => {
                if !crate::scip::orchestrator::is_capable(exe) {
                    Some(unavailable_sentence(label, exe))
                } else if check_policy(exe, policy).is_err() {
                    Some(policy_blocked_sentence(exe))
                } else {
                    Some(opt_in_sentence(label))
                }
            }
        }
    }
}

/// Extension class for blast honesty. Unwired sentences are not emitted here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlastPathClass {
    Wired {
        label: &'static str,
        exe: &'static str,
    },
    Unwired(&'static str),
    Silent,
}

const NO_SEED_NOTE: &str =
    "No seed symbols bound to the index (file+name or qualified_name required)";
pub(crate) const NO_CALLER_NOTE: &str = "No reverse callers found for bound seeds (native resolution included; zero edges is not isolation)";

pub(crate) const NO_REMOVED_CALLER_NOTE: &str =
    "No call that still names a removed function or class was found (zero edges is not isolation)";

pub(crate) const JAVA_CALLERS_UNKNOWN_NOTE: &str = "Callers may be missing for Java: a call is not followed on a value whose type is not written (a chain of calls, a lambda parameter), through a method reference or reflection, or into a type from outside the project.";

/// What to say about the callers of a changed symbol of `family`, or `None` when
/// an ordinary call from another file is followed. Every indexed language is
/// listed, and `cli_misleading_messages` checks each against the index.
fn unknown_callers_note(family: Family) -> Option<&'static str> {
    match family {
        Family::Rust | Family::Script | Family::C | Family::Python | Family::Go => None,
        Family::Java => Some(JAVA_CALLERS_UNKNOWN_NOTE),
    }
}

/// Add [`unknown_callers_note`] for the changed files that define symbols. When
/// all of them have one, "no callers found" would read as a result, so it goes.
pub(crate) fn push_unknown_callers(changes: &[ChangedFile], notes: &mut Vec<String>) {
    let found: Vec<Option<&str>> = changes
        .iter()
        .filter(|change| change.symbols.as_ref().is_some_and(|s| !s.is_empty()))
        .map(|change| file_family(&change.path.to_string_lossy()).and_then(unknown_callers_note))
        .collect();
    if found.iter().all(Option::is_none) {
        return;
    }
    if found.iter().all(Option::is_some) {
        notes.retain(|note| note != NO_CALLER_NOTE && note != NO_REMOVED_CALLER_NOTE);
    }
    notes.extend(found.into_iter().flatten().map(str::to_string));
    notes.sort_unstable();
    notes.dedup();
}

fn unavailable_sentence(label: &str, exe: &str) -> String {
    format!(
        "Optional SCIP augmentation unavailable for {label}: {exe} not available (capability probe). Native edges are unaffected. This command does not install an indexer."
    )
}

fn policy_blocked_sentence(exe: &str) -> String {
    format!(
        "Optional SCIP augmentation blocked by process policy for {exe}. Native edges are unaffected."
    )
}

fn opt_in_sentence(label: &str) -> String {
    format!(
        "Higher-precision {label} edges are opt-in via `ledgerful index --auto-scip` (not the default)."
    )
}

/// Classify one relative path. Skipped segments and unknown extensions are silent.
pub(crate) fn blast_lang_for_rel_path(rel: &str) -> BlastPathClass {
    if crate::scip::presence::skip_scip_rel_path(rel) {
        return BlastPathClass::Silent;
    }
    let normalized = normalize_path(rel);
    let basename = normalized.rsplit('/').next().unwrap_or(normalized.as_str());
    let ext = match basename.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => extension.to_ascii_lowercase(),
        _ => return BlastPathClass::Silent,
    };
    match ext.as_str() {
        "rs" => BlastPathClass::Wired {
            label: "Rust",
            exe: "rust-analyzer",
        },
        "ts" | "tsx" => BlastPathClass::Wired {
            label: "TypeScript",
            exe: "scip-typescript",
        },
        "py" | "pyi" => BlastPathClass::Wired {
            label: "Python",
            exe: "scip-python",
        },
        "go" => BlastPathClass::Unwired("SCIP indexer is not wired for Go."),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hxx" | "hh" => {
            BlastPathClass::Unwired("SCIP indexer is not wired for C/C++.")
        }
        "java" => BlastPathClass::Unwired("SCIP indexer is not wired for Java."),
        "kt" | "kts" => BlastPathClass::Unwired("SCIP indexer is not wired for Kotlin."),
        "scala" => BlastPathClass::Unwired("SCIP indexer is not wired for Scala."),
        "cs" => BlastPathClass::Unwired("SCIP indexer is not wired for C#."),
        "fs" => BlastPathClass::Unwired("SCIP indexer is not wired for F#."),
        "php" => BlastPathClass::Unwired("SCIP indexer is not wired for PHP."),
        "rb" => BlastPathClass::Unwired("SCIP indexer is not wired for Ruby."),
        "swift" => BlastPathClass::Unwired("SCIP indexer is not wired for Swift."),
        _ => BlastPathClass::Silent,
    }
}

fn push_wired_capability_notes(seeds: &[Seed], augment: &BlastAugment, notes: &mut Vec<String>) {
    let mut seen: BTreeSet<(&str, &str)> = BTreeSet::new();
    for seed in seeds {
        let rel = normalize_path(&seed.file_path);
        let BlastPathClass::Wired { label, exe } = blast_lang_for_rel_path(&rel) else {
            continue;
        };
        if !seen.insert((label, exe)) {
            continue;
        }
        if let Some(note) = augment.capability_note(label, exe) {
            notes.push(note);
        }
    }
}

fn push_unwired(notes: &mut Vec<String>, path: &Path) {
    let rel = path.to_string_lossy().replace('\\', "/");
    if let BlastPathClass::Unwired(sentence) = blast_lang_for_rel_path(&rel) {
        notes.push((*sentence).to_string());
    }
}

/// Unwired-language sentences for changed paths and `old_path`. Wired paths are silent.
pub(crate) fn unwired_honesty_notes(changes: &[crate::impact::packet::ChangedFile]) -> Vec<String> {
    let mut notes = Vec::new();
    for change in changes {
        push_unwired(&mut notes, &change.path);
        if let Some(old) = change.old_path.as_ref() {
            push_unwired(&mut notes, old);
        }
    }
    notes.sort_unstable();
    notes.dedup();
    notes
}

/// Absolute product ceiling (config may request up to this; never higher).
pub const BLAST_ABSOLUTE_CEILING: u32 = 3;

/// CLI-facing max depth (hard product rule).
pub const BLAST_CLI_MAX: u32 = 2;

/// Normalize path separators for deterministic seed matching.
pub fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
}

/// Binds changed symbols to index rows. Shared by blast and affected flows.
pub(crate) struct SeedLookup<'c> {
    by_qualified_name: rusqlite::Statement<'c>,
    by_file_and_name: rusqlite::Statement<'c>,
    changed_files: BTreeSet<String>,
}

impl<'c> SeedLookup<'c> {
    pub(crate) fn new(conn: &'c Connection, changes: &[ChangedFile]) -> rusqlite::Result<Self> {
        let select = format!(
            "SELECT ps.id, ps.symbol_name, pf.file_path, ps.qualified_name, {}
             FROM project_symbols ps
             JOIN project_files pf ON ps.file_id = pf.id",
            in_tests("ps")
        );
        Ok(Self {
            by_qualified_name: conn.prepare(&format!("{select} WHERE ps.qualified_name = ?1"))?,
            by_file_and_name: conn.prepare(&format!(
                "{select} WHERE pf.file_path = ?1 AND ps.symbol_name = ?2"
            ))?,
            changed_files: changes
                .iter()
                .flat_map(|change| std::iter::once(&change.path).chain(&change.old_path))
                .map(|path| normalize_path(&path.to_string_lossy()))
                .collect(),
        })
    }

    /// Index rows of one changed symbol: `qualified_name` in the symbol's file.
    /// Without such a row, both
    /// - `file_path` + `symbol_name`, and
    /// - `qualified_name` in another changed file: a moved symbol, or a renamed
    ///   file that is indexed only at its old place.
    ///
    /// A symbol without a qualified name, such as a free function, is indexed
    /// under its bare name.
    ///
    /// The test of a function has the function's bare name once that is gone. In an
    /// older index it is still `tests::render`, and that row is the test's (0783).
    ///
    /// A row in an unchanged file is never a seed, even with the same
    /// `qualified_name`: methods and test helpers of many files share one.
    pub(crate) fn rows(&mut self, file_path: &str, symbol: &Symbol) -> rusqlite::Result<Vec<Seed>> {
        let name = symbol.name.as_str();
        // With whether the row is one of the tests.
        let to_seed = |row: &rusqlite::Row<'_>| -> rusqlite::Result<(Seed, bool)> {
            let seed = Seed {
                symbol_id: row.get(0)?,
                name: row.get(1)?,
                file_path: normalize_path(&row.get::<_, String>(2)?),
                qualified_name: row.get(3)?,
                change: None,
            };
            Ok((seed, row.get(4)?))
        };
        let qualified_name = symbol
            .qualified_name
            .as_deref()
            .filter(|qn| !qn.is_empty())
            .unwrap_or(name);
        let mut same_name: Vec<(Seed, bool)> = self
            .by_qualified_name
            .query_map([qualified_name], to_seed)?
            .collect::<rusqlite::Result<_>>()?;
        let mut of_file: Vec<(Seed, bool)> = self
            .by_file_and_name
            .query_map([file_path, name], to_seed)?
            .collect::<rusqlite::Result<_>>()?;
        let seeds = |rows: Vec<(Seed, bool)>| rows.into_iter().map(|(seed, _)| seed).collect();
        if same_name
            .iter()
            .any(|(seed, _)| seed.file_path == file_path)
        {
            same_name.retain(|(seed, _)| seed.file_path == file_path);
            if symbol.is_in_tests() && !same_name.iter().any(|(_, test)| *test) {
                of_file.retain(|(seed, test)| {
                    let told = seed.qualified_name.as_deref().unwrap_or_default();
                    *test && told.strip_suffix(name).is_some_and(|m| m.ends_with("::"))
                });
                if !of_file.is_empty() {
                    return Ok(seeds(of_file));
                }
            }
            return Ok(seeds(same_name));
        }
        same_name.retain(|(seed, _)| self.changed_files.contains(&seed.file_path));
        same_name.append(&mut of_file);
        Ok(seeds(same_name))
    }
}

/// SQL for [`Symbol::is_in_tests`] of the symbol of `table`.
pub(super) fn in_tests(table: &str) -> String {
    format!("(instr(COALESCE({table}.metadata, ''), '\"{META_IN_TESTS}\"') > 0)")
}

/// SQL for the name that a report gives the symbol of `table`: its bare name, but
/// `tests::render` for a Rust item of the tests with a namesake outside them
/// (0783). A path from `crate::` is no such name.
pub(super) fn told_name(table: &str) -> String {
    format!(
        "CASE WHEN {table}.qualified_name LIKE '%::' || {table}.symbol_name
                   AND {table}.qualified_name NOT LIKE 'crate::%'
              THEN {table}.qualified_name ELSE {table}.symbol_name END"
    )
}

/// Resolve seed symbols from the impact packet against the index
/// (see [`SeedLookup::rows`]).
pub fn resolve_seeds(packet: &ImpactPacket, conn: &Connection) -> Result<Vec<Seed>> {
    let mut seeds: BTreeMap<i64, Seed> = BTreeMap::new();
    let mut lookup = SeedLookup::new(conn, &packet.changes).into_diagnostic()?;

    for change in &packet.changes {
        let Some(symbols) = change.symbols.as_ref() else {
            continue;
        };
        let file_path = normalize_path(&change.path.to_string_lossy());
        for symbol in symbols.iter().filter(|s| s.is_indexed()) {
            let rows = lookup.rows(&file_path, symbol).into_diagnostic()?;
            // Who makes an object is not touched by an edit of a method, whose own
            // callers are named (0899).
            let state = match packet.only_members_changed(change, symbol) {
                true => Some(SymbolChange::Unchanged),
                false => packet.symbol_change(change, symbol),
            };
            for row in rows {
                match seeds.entry(row.symbol_id) {
                    btree_map::Entry::Vacant(slot) => {
                        slot.insert(Seed {
                            change: state,
                            ..row
                        });
                    }
                    // Unchanged only when every symbol bound to the row is.
                    btree_map::Entry::Occupied(mut slot) => {
                        let seed = slot.get_mut();
                        if seed.is_unchanged()
                            || (seed.change.is_none() && state != Some(SymbolChange::Unchanged))
                        {
                            seed.change = state;
                        }
                    }
                }
            }
        }
    }

    let mut seeds: Vec<Seed> = seeds.into_values().collect();
    seeds.sort_by(|a, b| {
        a.file_path
            .cmp(&b.file_path)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.symbol_id.cmp(&b.symbol_id))
    });
    Ok(seeds)
}

/// Raw edge row before collapse / punchlist assembly.
#[derive(Debug, Clone)]
pub(super) struct RawEdge {
    pub(super) caller_id: i64,
    pub(super) caller_name: String,
    pub(super) caller_file: String,
    pub(super) callee_id: i64,
    pub(super) callee_name: String,
    pub(super) callee_file: String,
    pub(super) resolution_status: String,
    pub(super) evidence: String,
    pub(super) confidence: Option<f64>,
    /// First line of the caller, when the index has it.
    pub(super) caller_line: Option<u32>,
}

fn query_callers_of(
    conn: &Connection,
    callee_ids: &[i64],
    high_confidence_only: bool,
) -> Result<Vec<RawEdge>> {
    if callee_ids.is_empty() {
        return Ok(Vec::new());
    }

    let placeholders: String = callee_ids
        .iter()
        .enumerate()
        .map(|(i, _)| format!("?{}", i + 1))
        .collect::<Vec<_>>()
        .join(", ");

    let conf_filter = if high_confidence_only {
        " AND (se.resolution_status = 'RESOLVED' OR IFNULL(se.evidence, '') LIKE 'scip:%')"
    } else {
        ""
    };

    let sql = format!(
        "SELECT se.caller_symbol_id, {caller}, pf_caller.file_path,
                se.callee_symbol_id, {callee}, pf_callee.file_path,
                se.resolution_status, IFNULL(se.evidence, ''), se.confidence,
                ps_caller.line_start
         FROM structural_edges se
         JOIN project_symbols ps_caller ON se.caller_symbol_id = ps_caller.id
         JOIN project_files pf_caller ON se.caller_file_id = pf_caller.id
         JOIN project_symbols ps_callee ON se.callee_symbol_id = ps_callee.id
         JOIN project_files pf_callee ON se.callee_file_id = pf_callee.id
         WHERE se.callee_symbol_id IN ({placeholders})
           AND se.callee_symbol_id IS NOT NULL
           {conf_filter}",
        caller = told_name("ps_caller"),
        callee = told_name("ps_callee"),
    );

    let mut stmt = conn.prepare(&sql).into_diagnostic()?;
    let rows = stmt
        .query_map(params_from_iter(callee_ids.iter().copied()), |row| {
            let conf: f64 = row.get(8)?;
            Ok(RawEdge {
                caller_id: row.get(0)?,
                caller_name: row.get(1)?,
                caller_file: normalize_path(&row.get::<_, String>(2)?),
                callee_id: row.get(3)?,
                callee_name: row.get(4)?,
                callee_file: normalize_path(&row.get::<_, String>(5)?),
                resolution_status: row.get(6)?,
                evidence: row.get(7)?,
                confidence: Some(conf),
                caller_line: row.get(9)?,
            })
        })
        .into_diagnostic()?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row.into_diagnostic()?);
    }
    Ok(out)
}

/// The one definition of each edited seed that only declares a C or C++
/// function, by its id, with the id of the seed (0868). A call goes to the
/// definition, so a change of the declaration alone has no callers of its own.
fn defined_elsewhere(conn: &Connection, seeds: &[Seed]) -> Result<BTreeMap<i64, i64>> {
    let edited: BTreeSet<i64> = seeds
        .iter()
        .filter(|s| !s.is_unchanged() && file_family(&s.file_path) == Some(Family::C))
        .map(|s| s.symbol_id)
        .collect();
    let mut defined = BTreeMap::new();
    if edited.is_empty() {
        return Ok(defined);
    }
    let mut definitions: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for pair in c_definitions(conn)? {
        if edited.contains(&pair.declaration) {
            definitions
                .entry(pair.declaration)
                .or_default()
                .push(pair.definition);
        }
    }
    for (declaration, found) in definitions {
        // A definition that changed as well shows its callers as itself.
        if let [one] = found.as_slice()
            && !seeds.iter().any(|s| s.symbol_id == *one)
        {
            defined.insert(*one, declaration);
        }
    }
    Ok(defined)
}

/// A file that uses a function outside any function (0798). No symbol is the
/// caller, so it is no edge of the blast radius.
struct FileUseOf {
    callee_id: i64,
    callee_name: String,
    file: String,
    line: Option<u32>,
}

fn query_file_uses_of(conn: &Connection, callee_ids: &[i64]) -> Result<Vec<FileUseOf>> {
    if callee_ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = vec!["?"; callee_ids.len()].join(", ");
    let sql = format!(
        "SELECT u.callee_symbol_id, {callee}, pf.file_path, u.line
         FROM file_uses u
         JOIN project_symbols ps_callee ON ps_callee.id = u.callee_symbol_id
         JOIN project_files pf ON pf.id = u.file_id
         WHERE u.callee_symbol_id IN ({placeholders})
         ORDER BY pf.file_path, u.callee_symbol_id",
        callee = told_name("ps_callee"),
    );
    let mut stmt = conn.prepare(&sql).into_diagnostic()?;
    stmt.query_map(params_from_iter(callee_ids.iter().copied()), |row| {
        Ok(FileUseOf {
            callee_id: row.get(0)?,
            callee_name: row.get(1)?,
            file: normalize_path(&row.get::<_, String>(2)?),
            line: u32::try_from(row.get::<_, i64>(3)?).ok(),
        })
    })
    .into_diagnostic()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .into_diagnostic()
}

/// Collapse duplicate (caller, callee) pairs preferring highest-confidence row.
fn collapse_pairs(edges: Vec<RawEdge>) -> Vec<RawEdge> {
    let mut best: HashMap<(i64, i64), RawEdge> = HashMap::new();
    for edge in edges {
        let key = (edge.caller_id, edge.callee_id);
        match best.get(&key) {
            None => {
                best.insert(key, edge);
            }
            Some(existing) => {
                let new_p =
                    confidence_class(&edge.resolution_status, &edge.evidence).collapse_priority();
                let old_p = confidence_class(&existing.resolution_status, &existing.evidence)
                    .collapse_priority();
                // Prefer higher priority; on ties pick deterministic total order
                // (evidence, then resolution_status) so serde/JSON is stable.
                if new_p > old_p
                    || (new_p == old_p
                        && (&edge.evidence, &edge.resolution_status)
                            < (&existing.evidence, &existing.resolution_status))
                {
                    best.insert(key, edge);
                }
            }
        }
    }
    let mut collapsed: Vec<RawEdge> = best.into_values().collect();
    collapsed.sort_by(|a, b| {
        a.caller_file
            .cmp(&b.caller_file)
            .then_with(|| a.caller_name.cmp(&b.caller_name))
            .then_with(|| a.callee_file.cmp(&b.callee_file))
            .then_with(|| a.callee_name.cmp(&b.callee_name))
            // Twins of one name: a cap must always cut the same one.
            .then_with(|| (a.caller_id, a.callee_id).cmp(&(b.caller_id, b.callee_id)))
    });
    collapsed
}

fn raw_to_blast_edge(raw: &RawEdge, hop: u32) -> BlastEdge {
    // Class computed only on post-collapse survivors (callers pass collapsed RawEdge).
    let class = confidence_class(&raw.resolution_status, &raw.evidence);
    let expandable = edge_is_high_confidence(&raw.resolution_status, &raw.evidence);
    BlastEdge {
        hop,
        direction: "caller".to_string(),
        from_symbol: raw.caller_name.clone(),
        from_file: raw.caller_file.clone(),
        to_symbol: raw.callee_name.clone(),
        to_file: raw.callee_file.clone(),
        resolution_status: raw.resolution_status.clone(),
        evidence: raw.evidence.clone(),
        confidence: raw.confidence,
        expandable,
        confidence_class: class,
        callee_id: Some(raw.callee_id),
        from_line: raw.caller_line,
        to_edited: false,
    }
}

/// Compute bounded blast radius from bound seeds.
pub fn compute_blast(
    conn: &Connection,
    seeds: &[Seed],
    depth_requested: u32,
    depth_max: u32,
    caps: BlastCaps,
    augment: &BlastAugment,
) -> Result<BlastRadius> {
    let none = RemovedCallers::default();
    compute_blast_with_removed(
        conn,
        seeds,
        &none,
        depth_requested,
        depth_max,
        caps,
        augment,
    )
}

/// [`compute_blast`], with the calls that still name a removed function. They
/// count as callers of an edited symbol.
pub(crate) fn compute_blast_with_removed(
    conn: &Connection,
    seeds: &[Seed],
    removed: &RemovedCallers,
    depth_requested: u32,
    depth_max: u32,
    caps: BlastCaps,
    augment: &BlastAugment,
) -> Result<BlastRadius> {
    compute_blast_of_files(
        conn,
        seeds,
        removed,
        (depth_requested, depth_max),
        caps,
        augment,
        &mut CallerFiles::unchecked(),
    )
}

/// [`compute_blast_with_removed`] without the callers in files that
/// `caller_files` does not keep. `depth` is the requested and the largest depth.
pub(crate) fn compute_blast_of_files(
    conn: &Connection,
    seeds: &[Seed],
    removed: &RemovedCallers,
    depth: (u32, u32),
    caps: BlastCaps,
    augment: &BlastAugment,
    caller_files: &mut CallerFiles,
) -> Result<BlastRadius> {
    let (depth_requested, depth_max) = depth;
    let mut honesty_notes: Vec<String> = Vec::new();

    let ceiling = depth_max.clamp(1, BLAST_ABSOLUTE_CEILING);
    let depth_applied = depth_requested.clamp(1, ceiling);
    if depth_requested > ceiling {
        honesty_notes.push(format!(
            "Requested blast depth {depth_requested} clamped to {depth_applied} (ceiling {ceiling})"
        ));
    }

    let mut result = BlastRadius {
        depth_requested,
        depth_applied,
        edges: Vec::new(),
        must_touch_files: Vec::new(),
        must_touch_symbols: Vec::new(),
        test_hints: Vec::new(),
        honesty_notes: Vec::new(),
        confidence_summary: EdgeConfidenceSummary::default(),
        priority_files: BTreeSet::new(),
        outside_uses: BTreeMap::new(),
    };

    if seeds.is_empty() && removed.ids.is_empty() {
        result.honesty_notes.push(NO_SEED_NOTE.to_string());
        result.honesty_notes.extend(honesty_notes);
        result.honesty_notes.sort_unstable();
        result.honesty_notes.dedup();
        return Ok(result);
    }

    let seed_ids: Vec<i64> = seeds.iter().map(|s| s.symbol_id).collect();
    // The calls of a definition count for the declaration that was edited.
    let defined = defined_elsewhere(conn, seeds)?;
    let called_ids: Vec<i64> = seed_ids.iter().chain(defined.keys()).copied().collect();
    let total_budget = caps.total_edges;
    let mut all_edges: Vec<BlastEdge> = Vec::new();

    // --- Hop 1: reverse callers of seeds (all resolution statuses with bound callee) ---
    // Callers of what was edited, or not compared, come before the others.
    let edited_ids: BTreeSet<i64> = seeds
        .iter()
        .filter(|s| !s.is_unchanged())
        .map(|s| s.symbol_id)
        .chain(removed.ids.iter().copied())
        .collect();
    let mut found = query_callers_of(conn, &called_ids, false)?;
    for raw in &mut found {
        if let Some(&declaration) = defined.get(&raw.callee_id) {
            raw.callee_id = declaration;
        }
    }
    found.extend(removed.edges.iter().cloned());
    found.retain(|raw| caller_files.keeps(&raw.caller_file));
    let mut hop1_raw = collapse_pairs(found);
    // A reader has the changed files open already.
    let changed_files: BTreeSet<&str> = seeds
        .iter()
        .map(|s| s.file_path.as_str())
        .chain(removed.files.iter().map(String::as_str))
        .collect();
    let compared = !removed.ids.is_empty() || seeds.iter().any(|s| s.change.is_some());
    let edited_callers = put_first(&mut hop1_raw, &edited_ids, &changed_files);

    // What a cap leaves of the callers of edited symbols.
    let shown_edges = caps.fanout_per_hop.min(total_budget);
    let mut of_edited = String::new();
    if hop1_raw.len() > shown_edges && compared {
        let shown: BTreeSet<i64> = hop1_raw
            .iter()
            .take(shown_edges)
            .filter(|raw| edited_ids.contains(&raw.callee_id))
            .map(|raw| raw.caller_id)
            .collect();
        of_edited = format!(
            "; {} of {} callers of edited or uncompared symbols shown",
            shown.len(),
            edited_callers.len()
        );
    }
    let fanout_cut = hop1_raw.len() > caps.fanout_per_hop;
    let total_suffix = if fanout_cut { "" } else { of_edited.as_str() };
    let hop1_capped = apply_fanout(
        hop1_raw,
        caps.fanout_per_hop,
        &mut honesty_notes,
        1,
        &of_edited,
    );
    if compared {
        result.priority_files = hop1_capped
            .iter()
            .filter(|raw| edited_ids.contains(&raw.callee_id))
            .map(|raw| raw.caller_file.clone())
            .collect();
    }
    let mut expandable_ids: BTreeSet<i64> = BTreeSet::new();
    // Those of them that were reached through an edited symbol.
    let mut reached_ids: BTreeSet<i64> = BTreeSet::new();

    for raw in &hop1_capped {
        if all_edges.len() >= total_budget {
            honesty_notes.push(format!(
                "Total edge cap ({total_budget}) hit at hop 1; remaining edges omitted{total_suffix}"
            ));
            break;
        }
        let mut edge = raw_to_blast_edge(raw, 1);
        edge.to_edited = compared && edited_ids.contains(&raw.callee_id);
        if edge.expandable {
            expandable_ids.insert(raw.caller_id);
            if edited_ids.contains(&raw.callee_id) {
                reached_ids.insert(raw.caller_id);
            }
        }
        all_edges.push(edge);
    }

    // Honesty for AMBIGUOUS listed but not expanded
    let ambig_count = all_edges
        .iter()
        .filter(|e| e.hop == 1 && e.resolution_status == "AMBIGUOUS")
        .count();
    if ambig_count > 0 {
        honesty_notes.push(format!(
            "{ambig_count} AMBIGUOUS hop-1 edge(s) listed but not expanded transitively"
        ));
    }

    // --- Hop 2+: only from high-confidence-reached nodes, high-confidence edges ---
    if depth_applied >= 2 && !expandable_ids.is_empty() && all_edges.len() < total_budget {
        let mut frontier: Vec<i64> = expandable_ids.iter().copied().collect();
        frontier.sort_unstable();

        for hop in 2..=depth_applied {
            if frontier.is_empty() || all_edges.len() >= total_budget {
                break;
            }
            let mut found = query_callers_of(conn, &frontier, true /* high conf only */)?;
            found.retain(|raw| caller_files.keeps(&raw.caller_file));
            let mut hop_raw = collapse_pairs(found);
            put_first(&mut hop_raw, &reached_ids, &changed_files);
            let hop_capped =
                apply_fanout(hop_raw, caps.fanout_per_hop, &mut honesty_notes, hop, "");
            let mut next_reached: BTreeSet<i64> = BTreeSet::new();

            let mut next_frontier: BTreeSet<i64> = BTreeSet::new();
            for raw in &hop_capped {
                if all_edges.len() >= total_budget {
                    honesty_notes.push(format!(
                        "Total edge cap ({total_budget}) hit at hop {hop}; remaining edges omitted"
                    ));
                    break;
                }
                // Skip self-loops already listed as same pair at earlier hop? keep multi-hop path
                let edge = raw_to_blast_edge(raw, hop);
                if edge.expandable {
                    next_frontier.insert(raw.caller_id);
                    if reached_ids.contains(&raw.callee_id) {
                        next_reached.insert(raw.caller_id);
                    }
                }
                all_edges.push(edge);
            }
            frontier = next_frontier.into_iter().collect();
            frontier.sort_unstable();
            reached_ids = next_reached;
        }
    } else if depth_applied >= 2 && expandable_ids.is_empty() {
        honesty_notes
            .push("Hop >1 requested but no high-confidence hop-1 nodes to expand".to_string());
    }

    let mut file_uses = query_file_uses_of(conn, &called_ids)?;
    file_uses.retain(|used| caller_files.keeps(&used.file));
    for used in &mut file_uses {
        if let Some(&declaration) = defined.get(&used.callee_id) {
            used.callee_id = declaration;
        }
    }

    // Bound seeds and zero edges: native resolution ran. Capability notes are
    // separate facts and are omitted when any edge or use was found.
    if all_edges.is_empty() && file_uses.is_empty() {
        let note = if seeds.is_empty() {
            NO_REMOVED_CALLER_NOTE
        } else {
            NO_CALLER_NOTE
        };
        honesty_notes.push(note.to_string());
        push_wired_capability_notes(seeds, augment, &mut honesty_notes);
    }

    // Punchlist: neighbors only — seeds are already known via packet.changes.
    // Filter seed names/files on *both* sides so hop-2 cycles (seed ← A ← seed)
    // cannot reintroduce the changed seed into must-touch (codex R2 P2).
    let seed_names: BTreeSet<&str> = seeds.iter().map(|s| s.name.as_str()).collect();
    let seed_files: BTreeSet<&str> = seeds.iter().map(|s| s.file_path.as_str()).collect();
    let mut files: BTreeSet<String> = BTreeSet::new();
    let mut symbols: BTreeSet<String> = BTreeSet::new();
    for e in &all_edges {
        if !seed_files.contains(e.from_file.as_str()) {
            files.insert(e.from_file.clone());
        }
        if !seed_names.contains(e.from_symbol.as_str()) {
            symbols.insert(e.from_symbol.clone());
        }
        // A removed function is nothing to touch.
        if e.evidence.starts_with(REMOVED_EVIDENCE) {
            continue;
        }
        if !seed_files.contains(e.to_file.as_str()) {
            files.insert(e.to_file.clone());
        }
        if !seed_names.contains(e.to_symbol.as_str()) {
            symbols.insert(e.to_symbol.clone());
        }
    }

    // A file that uses a seed outside any function has no symbol: it is a file
    // to look at and no edge. `true` for a use of an edited seed.
    let mut using: BTreeMap<&str, bool> = BTreeMap::new();
    for used in &file_uses {
        if !seed_files.contains(used.file.as_str()) {
            *using.entry(used.file.as_str()).or_default() |= edited_ids.contains(&used.callee_id);
        }
    }
    let mut using: Vec<(&str, bool)> = using.into_iter().collect();
    using.sort_by_key(|&(_, edited)| !edited);
    if using.len() > caps.fanout_per_hop {
        honesty_notes.push(capped_files_note(caps.fanout_per_hop, using.len()));
        using.truncate(caps.fanout_per_hop);
    }
    for (file, edited) in using {
        files.insert(file.to_string());
        let uses: Vec<&FileUseOf> = file_uses.iter().filter(|used| used.file == file).collect();
        let first = uses
            .iter()
            .min_by_key(|used| (!edited_ids.contains(&used.callee_id), used.line));
        if let Some(first) = first {
            let used = OutsideUse {
                symbol: first.callee_name.clone(),
                line: first.line,
                more: uses.len().saturating_sub(1),
            };
            result.outside_uses.insert(file.to_string(), used);
        }
        if compared && edited {
            result.priority_files.insert(file.to_string());
        }
    }

    if all_edges
        .iter()
        .any(|e| e.evidence.starts_with(REMOVED_EVIDENCE))
    {
        honesty_notes.push(format!(
            "Calls and uses that still name a removed function or class are listed as not resolved; their evidence starts with `{REMOVED_EVIDENCE}`"
        ));
    }

    all_edges.sort_unstable();
    result.confidence_summary = EdgeConfidenceSummary::from_blast_edges(&all_edges);
    result.edges = all_edges;
    result.must_touch_files = files.into_iter().collect();
    result.must_touch_symbols = symbols.into_iter().collect();
    honesty_notes.sort_unstable();
    honesty_notes.dedup();
    result.honesty_notes = honesty_notes;
    Ok(result)
}

/// Move the calls to a symbol of `first` to the front and return their callers.
/// In each group callers outside `changed_files` lead; the order is kept
/// otherwise.
fn put_first(
    edges: &mut [RawEdge],
    first: &BTreeSet<i64>,
    changed_files: &BTreeSet<&str>,
) -> BTreeSet<i64> {
    let callers: BTreeSet<i64> = edges
        .iter()
        .filter(|edge| first.contains(&edge.callee_id))
        .map(|edge| edge.caller_id)
        .collect();
    edges.sort_by_key(|edge| {
        (
            !first.contains(&edge.callee_id),
            changed_files.contains(edge.caller_file.as_str()),
        )
    });
    callers
}

fn apply_fanout(
    mut edges: Vec<RawEdge>,
    fanout: usize,
    notes: &mut Vec<String>,
    hop: u32,
    suffix: &str,
) -> Vec<RawEdge> {
    if edges.len() > fanout {
        notes.push(format!(
            "Hop {hop} fan-out capped at {fanout} (had {} edges after pair collapse){suffix}",
            edges.len()
        ));
        edges.truncate(fanout);
    }
    edges
}

/// The seeds whose callers and users are a risk reason: not the same as before,
/// and not in a file of which only the tests were edited.
fn touched_seeds(seeds: &[Seed], packet: &ImpactPacket) -> BTreeSet<i64> {
    let only_tests: BTreeSet<String> = primary_changes(&packet.changes)
        .into_iter()
        .filter(|change| packet.production_unchanged(change))
        .flat_map(|change| std::iter::once(&change.path).chain(&change.old_path))
        .map(|path| normalize_path(&path.to_string_lossy()))
        .collect();
    seeds
        .iter()
        .filter(|seed| !seed.is_unchanged() && !only_tests.contains(&seed.file_path))
        .map(|seed| seed.symbol_id)
        .collect()
}

const CAPPED_FILES_NOTE: &str = "Files that use a changed function outside any function capped at";

fn capped_files_note(fanout: usize, had: usize) -> String {
    format!("{CAPPED_FILES_NOTE} {fanout} (had {had})")
}

/// The couplings of the files that use a touched function outside any function
/// (0798). The caller of such a coupling is the file. As many files as the
/// blast radius lists, and the same ones: those that hold a seed come last.
/// Each with the id of the function.
pub(crate) fn file_use_couplings(
    conn: &Connection,
    seeds: &[Seed],
    packet: &ImpactPacket,
    fanout: usize,
    notes: &mut Vec<String>,
    caller_files: &mut CallerFiles,
) -> Result<Vec<(i64, StructuralCoupling)>> {
    let touched: Vec<i64> = touched_seeds(seeds, packet).into_iter().collect();
    let defined = defined_elsewhere(conn, seeds)?;
    let called: Vec<i64> = touched.iter().chain(defined.keys()).copied().collect();
    let mut uses = query_file_uses_of(conn, &called)?;
    uses.retain(|used| caller_files.keeps(&used.file));
    for used in &mut uses {
        if let Some(&declaration) = defined.get(&used.callee_id) {
            used.callee_id = declaration;
        }
    }
    let seed_files: BTreeSet<&str> = seeds.iter().map(|s| s.file_path.as_str()).collect();
    let files: BTreeSet<(bool, String)> = uses
        .iter()
        .map(|used| (seed_files.contains(used.file.as_str()), used.file.clone()))
        .collect();
    if files.len() > fanout && !notes.iter().any(|n| n.starts_with(CAPPED_FILES_NOTE)) {
        notes.push(capped_files_note(fanout, files.len()));
    }
    let kept: BTreeSet<String> = files
        .into_iter()
        .take(fanout)
        .map(|(_, file)| file)
        .collect();
    Ok(uses
        .into_iter()
        .filter(|used| kept.contains(&used.file))
        .map(|used| {
            let coupling = StructuralCoupling {
                caller_symbol_name: used.file.clone(),
                callee_symbol_name: used.callee_name,
                caller_file_path: PathBuf::from(used.file),
                caller_is_test: false,
            };
            (used.callee_id, coupling)
        })
        .collect())
}

/// Derive legacy structural_couplings from hop-1 reverse-caller edges (single writer).
/// Each is a risk reason, so a call of a symbol that is the same as before gives
/// none, nor does a call into a file of which only the tests were edited.
pub fn derive_structural_couplings(
    blast: &BlastRadius,
    seeds: &[Seed],
    packet: &ImpactPacket,
) -> Vec<StructuralCoupling> {
    let touched = touched_seeds(seeds, packet);
    let mut out: Vec<StructuralCoupling> = blast
        .edges
        .iter()
        .filter(|e| e.hop == 1 && e.direction == "caller")
        .filter(|e| {
            e.evidence.starts_with(REMOVED_EVIDENCE)
                || e.callee_id.is_some_and(|id| touched.contains(&id))
        })
        .map(|e| StructuralCoupling {
            caller_symbol_name: e.from_symbol.clone(),
            callee_symbol_name: e.to_symbol.clone(),
            caller_file_path: PathBuf::from(&e.from_file),
            caller_is_test: false,
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// First production writer for `test_coverage` / test hints from `test_mapping`
/// and the links of `unnamed_tests`.
pub fn populate_test_coverage(
    conn: &Connection,
    seeds: &[Seed],
) -> Result<(Vec<TestCoverage>, Vec<String>)> {
    if seeds.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }

    // Fail soft if table missing
    let table_ok: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='test_mapping'",
            [],
            |row| row.get::<_, i64>(0).map(|c| c > 0),
        )
        .unwrap_or(false);
    if !table_ok {
        return Ok((Vec::new(), Vec::new()));
    }

    let seed_ids: Vec<i64> = seeds.iter().map(|s| s.symbol_id).collect();
    let placeholders: String = seed_ids
        .iter()
        .enumerate()
        .map(|(i, _)| format!("?{}", i + 1))
        .collect::<Vec<_>>()
        .join(", ");

    let sql = format!(
        "SELECT ps_tested.symbol_name, pf_tested.file_path,
                ps_test.symbol_name, pf_test.file_path,
                tm.confidence, tm.mapping_kind
         FROM test_mapping tm
         JOIN project_symbols ps_tested ON tm.tested_symbol_id = ps_tested.id
         JOIN project_files pf_tested ON tm.tested_file_id = pf_tested.id
         JOIN project_symbols ps_test ON tm.test_symbol_id = ps_test.id
         JOIN project_files pf_test ON tm.test_file_id = pf_test.id
         WHERE tm.tested_symbol_id IN ({placeholders})"
    );

    let mut stmt = match conn.prepare(&sql) {
        Ok(s) => s,
        Err(_) => return Ok((Vec::new(), Vec::new())),
    };

    let rows = match stmt.query_map(params_from_iter(seed_ids.iter().copied()), |row| {
        Ok((
            row.get::<_, String>(0)?,
            normalize_path(&row.get::<_, String>(1)?),
            row.get::<_, String>(2)?,
            normalize_path(&row.get::<_, String>(3)?),
            row.get::<_, f64>(4)?,
            row.get::<_, String>(5)?,
        ))
    }) {
        Ok(r) => r,
        Err(_) => return Ok((Vec::new(), Vec::new())),
    };

    // Group covering tests by (changed_symbol, changed_file)
    let mut grouped: BTreeMap<(String, String), Vec<CoveringTest>> = BTreeMap::new();
    let mut hints: BTreeSet<String> = BTreeSet::new();

    for row in rows {
        let Ok((changed_sym, changed_file, test_sym, test_file, conf, kind)) = row else {
            continue;
        };
        hints.insert(format!("{test_file}::{test_sym}"));
        grouped
            .entry((changed_sym, changed_file))
            .or_default()
            .push(CoveringTest {
                test_file,
                test_symbol: Some(test_sym),
                confidence: conf,
                mapping_kind: kind,
            });
    }

    // Test files whose test the index cannot name (0833, 0835). A failed read
    // leaves them out, as above; the gap report then disagrees and says so.
    for link in unnamed_tests::by_symbols(conn, &seed_ids).unwrap_or_default() {
        hints.insert(link.test_file.clone());
        // Only functions have covering tests; see `test_gaps`.
        if link.symbol_kind != "Function" {
            continue;
        }
        grouped
            .entry((link.symbol, link.tested_file))
            .or_default()
            .push(CoveringTest {
                test_file: link.test_file,
                test_symbol: None,
                confidence: 1.0,
                mapping_kind: unnamed_tests::KIND.to_string(),
            });
    }

    let mut coverage: Vec<TestCoverage> = grouped
        .into_iter()
        .map(|((changed_symbol, changed_file), mut covering_tests)| {
            covering_tests.sort_unstable();
            // Two functions of one name in the file share this entry (0834).
            covering_tests.dedup();
            TestCoverage {
                changed_symbol,
                changed_file,
                covering_tests,
            }
        })
        .collect();
    coverage.sort_unstable();
    let test_hints: Vec<String> = hints.into_iter().collect();
    Ok((coverage, test_hints))
}

/// Apply CLI `--blast-depth` to config: clamp to 1..=min(2, config.blast_depth_max, 3).
/// Returns honesty note when clamped from a higher request.
pub fn apply_cli_blast_depth(
    config_depth: &mut u32,
    config_max: u32,
    requested: Option<u32>,
) -> Option<String> {
    let Some(n) = requested else {
        // Still clamp config defaults to absolute ceiling
        let ceiling = config_max.clamp(1, BLAST_ABSOLUTE_CEILING);
        *config_depth = (*config_depth).clamp(1, ceiling);
        return None;
    };

    let cli_ceiling = BLAST_CLI_MAX
        .min(config_max)
        .clamp(1, BLAST_ABSOLUTE_CEILING);
    let applied = if n == 0 { 1 } else { n.min(cli_ceiling) };
    let note = if n > cli_ceiling {
        Some(format!(
            "CLI --blast-depth {n} clamped to {applied} (CLI max {cli_ceiling})"
        ))
    } else if n == 0 {
        Some("CLI --blast-depth 0 treated as 1".to_string())
    } else {
        None
    };
    *config_depth = applied;
    note
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::impact::packet::{
        ChangedFile, FileAnalysisStatus, FileBasis, PreviousContent, SymbolComparison, symbol_id,
    };
    use crate::index::symbols::SymbolKind;
    use crate::state::migrations::get_migrations;
    use rusqlite::Connection;

    fn setup_conn() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        conn
    }

    fn insert_file(conn: &Connection, path: &str) -> i64 {
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, 'Rust', 'h', 1, '2026-01-01T00:00:00Z')",
            [path],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn insert_symbol(conn: &Connection, file_id: i64, name: &str, qn: &str) -> i64 {
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at)
             VALUES (?1, ?2, ?3, 'Function', '2026-01-01T00:00:00Z')",
            rusqlite::params![file_id, qn, name],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn insert_edge(
        conn: &Connection,
        caller_id: i64,
        caller_file: i64,
        callee_id: i64,
        callee_file: i64,
        status: &str,
        evidence: &str,
    ) {
        conn.execute(
            "INSERT INTO structural_edges
             (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id,
              call_kind, resolution_status, confidence, evidence)
             VALUES (?1, ?2, ?3, ?4, 'DIRECT', ?5, 1.0, ?6)",
            rusqlite::params![
                caller_id,
                caller_file,
                callee_id,
                callee_file,
                status,
                evidence
            ],
        )
        .unwrap();
    }

    fn packet_with_symbol(path: &str, name: &str, qn: Option<&str>) -> ImpactPacket {
        ImpactPacket {
            changes: vec![ChangedFile {
                path: PathBuf::from(path),
                status: "Modified".to_string(),
                old_path: None,
                is_staged: false,
                symbols: Some(vec![Symbol {
                    name: name.into(),
                    kind: SymbolKind::Function,
                    is_public: true,
                    cognitive_complexity: None,
                    cyclomatic_complexity: None,
                    line_start: None,
                    line_end: None,
                    qualified_name: qn.map(|s| s.to_string()),
                    byte_start: None,
                    byte_end: None,
                    entrypoint_kind: None,
                    metadata: std::collections::BTreeMap::new(),
                }]),
                imports: None,
                runtime_usage: None,
                analysis_status: FileAnalysisStatus::default(),
                analysis_warnings: Vec::new(),
                api_routes: Vec::new(),
                data_models: Vec::new(),
                ci_gates: Vec::new(),
            }],
            ..Default::default()
        }
    }

    #[test]
    fn blast_removed_without_a_call_says_so() {
        let conn = setup_conn();
        let removed = RemovedCallers {
            ids: BTreeSet::from([-1]),
            ..RemovedCallers::default()
        };
        let blast = compute_blast_with_removed(
            &conn,
            &[],
            &removed,
            1,
            3,
            BlastCaps::default(),
            &BlastAugment::silent(),
        )
        .unwrap();
        assert_eq!(blast.honesty_notes, [NO_REMOVED_CALLER_NOTE]);
    }

    #[test]
    fn blast_resolved_listed() {
        let conn = setup_conn();
        let seed_f = insert_file(&conn, "src/seed.rs");
        let caller_f = insert_file(&conn, "src/caller.rs");
        let seed = insert_symbol(&conn, seed_f, "seed_fn", "crate::seed_fn");
        let caller = insert_symbol(&conn, caller_f, "caller_fn", "crate::caller_fn");
        insert_edge(
            &conn,
            caller,
            caller_f,
            seed,
            seed_f,
            "RESOLVED",
            "call_expr",
        );

        let packet = packet_with_symbol("src/seed.rs", "seed_fn", Some("crate::seed_fn"));
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        assert_eq!(seeds.len(), 1);

        let blast = compute_blast(
            &conn,
            &seeds,
            1,
            3,
            BlastCaps::default(),
            &BlastAugment::silent(),
        )
        .unwrap();
        assert_eq!(blast.depth_applied, 1);
        assert_eq!(blast.edges.len(), 1);
        assert_eq!(blast.edges[0].from_symbol, "caller_fn");
        assert_eq!(blast.edges[0].resolution_status, "RESOLVED");
        assert!(blast.edges[0].expandable);
        assert!(blast.must_touch_files.iter().any(|f| f == "src/caller.rs"));
    }

    #[test]
    fn blast_hop2_cycle_does_not_reintroduce_seed_in_must_touch() {
        // seed ← A RESOLVED; A ← seed RESOLVED (cycle). Edge list may include seed as
        // hop-2 caller, but must-touch must not list the seed file/symbol.
        let conn = setup_conn();
        let seed_f = insert_file(&conn, "src/seed.rs");
        let a_f = insert_file(&conn, "src/a.rs");
        let seed = insert_symbol(&conn, seed_f, "seed_fn", "crate::seed_fn");
        let a = insert_symbol(&conn, a_f, "a_fn", "crate::a_fn");
        insert_edge(&conn, a, a_f, seed, seed_f, "RESOLVED", "call_expr");
        insert_edge(&conn, seed, seed_f, a, a_f, "RESOLVED", "scip:ref");

        let packet = packet_with_symbol("src/seed.rs", "seed_fn", Some("crate::seed_fn"));
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        let blast = compute_blast(
            &conn,
            &seeds,
            2,
            3,
            BlastCaps::default(),
            &BlastAugment::silent(),
        )
        .unwrap();

        assert!(
            !blast.must_touch_files.iter().any(|f| f == "src/seed.rs"),
            "seed file must not re-enter mustTouch via hop-2 cycle: {:?}",
            blast.must_touch_files
        );
        assert!(
            !blast.must_touch_symbols.iter().any(|s| s == "seed_fn"),
            "seed symbol must not re-enter mustTouch via hop-2 cycle: {:?}",
            blast.must_touch_symbols
        );
        assert!(
            blast.must_touch_files.iter().any(|f| f == "src/a.rs"),
            "neighbor a.rs still listed"
        );
    }

    #[test]
    fn blast_hop2_expands_only_high_confidence_path() {
        let conn = setup_conn();
        let seed_f = insert_file(&conn, "src/seed.rs");
        let a_f = insert_file(&conn, "src/a.rs");
        let b_f = insert_file(&conn, "src/b.rs");
        let seed = insert_symbol(&conn, seed_f, "seed_fn", "crate::seed_fn");
        let a = insert_symbol(&conn, a_f, "a_fn", "crate::a_fn");
        let b = insert_symbol(&conn, b_f, "b_fn", "crate::b_fn");
        // seed ← A RESOLVED; A ← B RESOLVED → B at hop-2
        insert_edge(&conn, a, a_f, seed, seed_f, "RESOLVED", "call_expr");
        insert_edge(&conn, b, b_f, a, a_f, "RESOLVED", "scip:ref");

        let packet = packet_with_symbol("src/seed.rs", "seed_fn", Some("crate::seed_fn"));
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        let blast = compute_blast(
            &conn,
            &seeds,
            2,
            3,
            BlastCaps::default(),
            &BlastAugment::silent(),
        )
        .unwrap();

        assert!(
            blast
                .edges
                .iter()
                .any(|e| e.hop == 1 && e.from_symbol == "a_fn")
        );
        assert!(
            blast
                .edges
                .iter()
                .any(|e| e.hop == 2 && e.from_symbol == "b_fn"),
            "B must appear at hop-2 when discovery edge was high-confidence"
        );
    }

    #[test]
    fn blast_ambiguous_hop1_listed_not_expanded() {
        let conn = setup_conn();
        let seed_f = insert_file(&conn, "src/seed.rs");
        let a_f = insert_file(&conn, "src/a.rs");
        let b_f = insert_file(&conn, "src/b.rs");
        let seed = insert_symbol(&conn, seed_f, "seed_fn", "crate::seed_fn");
        let a = insert_symbol(&conn, a_f, "a_fn", "crate::a_fn");
        let b = insert_symbol(&conn, b_f, "b_fn", "crate::b_fn");
        // seed ← A AMBIGUOUS; A ← B RESOLVED (transitive trap)
        insert_edge(&conn, a, a_f, seed, seed_f, "AMBIGUOUS", "call_expr");
        insert_edge(&conn, b, b_f, a, a_f, "RESOLVED", "call_expr");

        let packet = packet_with_symbol("src/seed.rs", "seed_fn", Some("crate::seed_fn"));
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        let blast = compute_blast(
            &conn,
            &seeds,
            2,
            3,
            BlastCaps::default(),
            &BlastAugment::silent(),
        )
        .unwrap();

        assert!(
            blast.edges.iter().any(|e| e.hop == 1
                && e.from_symbol == "a_fn"
                && e.resolution_status == "AMBIGUOUS")
        );
        assert!(
            !blast.edges.iter().any(|e| e.from_symbol == "b_fn"),
            "B must not appear at hop-2 when A was AMBIGUOUS"
        );
        assert!(
            blast.honesty_notes.iter().any(|n| n.contains("AMBIGUOUS")),
            "honesty notes should mention AMBIGUOUS non-expansion"
        );
    }

    #[test]
    fn blast_unresolved_and_capped_never_expand() {
        let conn = setup_conn();
        let seed_f = insert_file(&conn, "src/seed.rs");
        let u_f = insert_file(&conn, "src/u.rs");
        let c_f = insert_file(&conn, "src/c.rs");
        let outer_f = insert_file(&conn, "src/outer.rs");
        let seed = insert_symbol(&conn, seed_f, "seed_fn", "crate::seed_fn");
        let u = insert_symbol(&conn, u_f, "u_fn", "crate::u_fn");
        let c = insert_symbol(&conn, c_f, "c_fn", "crate::c_fn");
        let outer = insert_symbol(&conn, outer_f, "outer_fn", "crate::outer_fn");
        insert_edge(&conn, u, u_f, seed, seed_f, "UNRESOLVED", "call_expr");
        insert_edge(&conn, c, c_f, seed, seed_f, "CAPPED", "call_expr");
        // outer calls u with RESOLVED — must not pull via UNRESOLVED u
        insert_edge(&conn, outer, outer_f, u, u_f, "RESOLVED", "call_expr");

        let packet = packet_with_symbol("src/seed.rs", "seed_fn", Some("crate::seed_fn"));
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        let blast = compute_blast(
            &conn,
            &seeds,
            2,
            3,
            BlastCaps::default(),
            &BlastAugment::silent(),
        )
        .unwrap();

        assert!(blast.edges.iter().any(|e| e.from_symbol == "u_fn"));
        assert!(blast.edges.iter().any(|e| e.from_symbol == "c_fn"));
        assert!(!blast.edges.iter().any(|e| e.from_symbol == "outer_fn"));
        assert!(!blast.edges.iter().any(|e| e.expandable
            && (e.resolution_status == "UNRESOLVED" || e.resolution_status == "CAPPED")));
    }

    #[test]
    fn blast_collapse_prefers_scip_over_ambiguous() {
        let conn = setup_conn();
        let seed_f = insert_file(&conn, "src/seed.rs");
        let caller_f = insert_file(&conn, "src/caller.rs");
        let seed = insert_symbol(&conn, seed_f, "seed_fn", "crate::seed_fn");
        let caller = insert_symbol(&conn, caller_f, "caller_fn", "crate::caller_fn");
        insert_edge(
            &conn,
            caller,
            caller_f,
            seed,
            seed_f,
            "AMBIGUOUS",
            "call_expr",
        );
        insert_edge(
            &conn, caller, caller_f, seed, seed_f, "RESOLVED", "scip:ref",
        );

        let packet = packet_with_symbol("src/seed.rs", "seed_fn", Some("crate::seed_fn"));
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        let blast = compute_blast(
            &conn,
            &seeds,
            2,
            3,
            BlastCaps::default(),
            &BlastAugment::silent(),
        )
        .unwrap();

        assert_eq!(blast.edges.len(), 1, "pair must collapse to one edge");
        assert_eq!(blast.edges[0].evidence, "scip:ref");
        assert!(
            blast.edges[0].expandable,
            "scip/RESOLVED must be expandable"
        );
    }

    #[test]
    fn blast_common_name_seed_trap() {
        let conn = setup_conn();
        let a_f = insert_file(&conn, "src/a.rs");
        let b_f = insert_file(&conn, "src/b.rs");
        let caller_a_f = insert_file(&conn, "src/caller_a.rs");
        let caller_b_f = insert_file(&conn, "src/caller_b.rs");
        let new_a = insert_symbol(&conn, a_f, "new", "crate::a::new");
        let new_b = insert_symbol(&conn, b_f, "new", "crate::b::new");
        let ca = insert_symbol(&conn, caller_a_f, "call_a", "crate::call_a");
        let cb = insert_symbol(&conn, caller_b_f, "call_b", "crate::call_b");
        insert_edge(&conn, ca, caller_a_f, new_a, a_f, "RESOLVED", "call_expr");
        insert_edge(&conn, cb, caller_b_f, new_b, b_f, "RESOLVED", "call_expr");

        // Change only a.rs::new — must not pull callers of b.rs::new
        let packet = packet_with_symbol("src/a.rs", "new", Some("crate::a::new"));
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        assert_eq!(seeds.len(), 1);
        assert_eq!(seeds[0].symbol_id, new_a);

        let blast = compute_blast(
            &conn,
            &seeds,
            1,
            3,
            BlastCaps::default(),
            &BlastAugment::silent(),
        )
        .unwrap();
        assert_eq!(blast.edges.len(), 1);
        assert_eq!(blast.edges[0].from_symbol, "call_a");
        assert!(
            !blast.edges.iter().any(|e| e.from_symbol == "call_b"),
            "common-name bare join must not fan into b.rs callers"
        );
    }

    #[test]
    fn blast_shared_qualified_name_stays_in_the_changed_file() {
        // The indexer writes `DirGuard.new` for every `DirGuard` of the project.
        let conn = setup_conn();
        let a_f = insert_file(&conn, "src/tests.rs");
        let b_f = insert_file(&conn, "tests/common/mod.rs");
        let new_a = insert_symbol(&conn, a_f, "new", "DirGuard.new");
        let new_b = insert_symbol(&conn, b_f, "new", "DirGuard.new");

        for (path, id) in [("src/tests.rs", new_a), ("tests/common/mod.rs", new_b)] {
            let packet = packet_with_symbol(path, "new", Some("DirGuard.new"));
            let seeds = resolve_seeds(&packet, &conn).unwrap();
            let ids: Vec<i64> = seeds.iter().map(|seed| seed.symbol_id).collect();
            assert_eq!(ids, [id], "{path}");
        }

        // A new, unindexed helper is not the helper of an unchanged file.
        let packet = packet_with_symbol("src/new.rs", "new", Some("DirGuard.new"));
        assert!(resolve_seeds(&packet, &conn).unwrap().is_empty());
    }

    #[test]
    fn blast_moved_symbol_binds_to_its_old_place() {
        let conn = setup_conn();
        let old_f = insert_file(&conn, "src/old.rs");
        let other_f = insert_file(&conn, "src/other.rs");
        let moved = insert_symbol(&conn, old_f, "run", "Job.run");
        insert_symbol(&conn, other_f, "run", "Job.run");

        let mut packet = packet_with_symbol("src/new.rs", "run", Some("Job.run"));
        packet.changes[0].old_path = Some(PathBuf::from("src\\old.rs"));
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        assert_eq!(seeds.len(), 1, "{seeds:?}");
        assert_eq!(seeds[0].symbol_id, moved);

        // A free function has no qualified name in the packet.
        let free = insert_symbol(&conn, old_f, "text", "text");
        insert_symbol(&conn, other_f, "text", "text");
        packet.changes.push(packet.changes[0].clone());
        if let Some(symbols) = packet.changes[1].symbols.as_mut() {
            symbols[0].name = "text".into();
            symbols[0].qualified_name = None;
        }
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        let ids: Vec<i64> = seeds.iter().map(|seed| seed.symbol_id).collect();
        assert_eq!(ids, [moved, free]);
        packet.changes.truncate(1);

        // Another `run` at the new place does not hide the moved one.
        let new_f = insert_file(&conn, "src/new.rs");
        let task = insert_symbol(&conn, new_f, "run", "Task.run");
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        let ids: Vec<i64> = seeds.iter().map(|seed| seed.symbol_id).collect();
        assert_eq!(ids, [task, moved]);
    }

    #[test]
    fn blast_common_name_file_only_match() {
        // Without QN, file+name must still isolate.
        let conn = setup_conn();
        let a_f = insert_file(&conn, "src/a.rs");
        let b_f = insert_file(&conn, "src/b.rs");
        let caller_a_f = insert_file(&conn, "src/caller_a.rs");
        let caller_b_f = insert_file(&conn, "src/caller_b.rs");
        let new_a = insert_symbol(&conn, a_f, "new", "crate::a::new");
        let new_b = insert_symbol(&conn, b_f, "new", "crate::b::new");
        let ca = insert_symbol(&conn, caller_a_f, "call_a", "crate::call_a");
        let cb = insert_symbol(&conn, caller_b_f, "call_b", "crate::call_b");
        insert_edge(&conn, ca, caller_a_f, new_a, a_f, "RESOLVED", "call_expr");
        insert_edge(&conn, cb, caller_b_f, new_b, b_f, "RESOLVED", "call_expr");

        let packet = packet_with_symbol("src/a.rs", "new", None);
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        assert_eq!(seeds.len(), 1);
        let blast = compute_blast(
            &conn,
            &seeds,
            1,
            3,
            BlastCaps::default(),
            &BlastAugment::silent(),
        )
        .unwrap();
        assert_eq!(blast.edges.len(), 1);
        assert_eq!(blast.edges[0].from_symbol, "call_a");
    }

    #[test]
    fn blast_resolve_seeds_shared_qn_dedups_and_sorts() {
        // Two `foo` symbols share QN `crate::foo` plus distinct `bar`;
        // prepared QN reuse must collapse the foos to one seed (len 2 total)
        // and keep (file_path, name, symbol_id) order.
        let conn = setup_conn();
        let a_f = insert_file(&conn, "src/a.rs");
        let b_f = insert_file(&conn, "src/b.rs");
        let foo = insert_symbol(&conn, a_f, "foo", "crate::foo");
        let bar = insert_symbol(&conn, b_f, "bar", "crate::bar");

        let mut packet = packet_with_symbol("src/b.rs", "bar", Some("crate::bar"));
        packet.changes.push(ChangedFile {
            path: PathBuf::from("src/a.rs"),
            status: "Modified".to_string(),
            old_path: None,
            is_staged: false,
            symbols: Some(vec![
                Symbol {
                    name: "foo".into(),
                    kind: SymbolKind::Function,
                    is_public: true,
                    cognitive_complexity: None,
                    cyclomatic_complexity: None,
                    line_start: None,
                    line_end: None,
                    qualified_name: Some("crate::foo".into()),
                    byte_start: None,
                    byte_end: None,
                    entrypoint_kind: None,
                    metadata: std::collections::BTreeMap::new(),
                },
                Symbol {
                    name: "foo".into(),
                    kind: SymbolKind::Function,
                    is_public: true,
                    cognitive_complexity: None,
                    cyclomatic_complexity: None,
                    line_start: None,
                    line_end: None,
                    qualified_name: Some("crate::foo".into()),
                    byte_start: None,
                    byte_end: None,
                    entrypoint_kind: None,
                    metadata: std::collections::BTreeMap::new(),
                },
            ]),
            imports: None,
            runtime_usage: None,
            analysis_status: FileAnalysisStatus::default(),
            analysis_warnings: Vec::new(),
            api_routes: Vec::new(),
            data_models: Vec::new(),
            ci_gates: Vec::new(),
        });

        let seeds = resolve_seeds(&packet, &conn).unwrap();
        assert_eq!(
            seeds.len(),
            2,
            "two foos sharing QN plus bar must collapse to 2 seeds"
        );
        assert_eq!(seeds[0].symbol_id, foo);
        assert_eq!(seeds[0].name, "foo");
        assert_eq!(seeds[0].file_path, "src/a.rs");
        assert_eq!(seeds[0].qualified_name.as_deref(), Some("crate::foo"));
        assert_eq!(seeds[1].symbol_id, bar);
        assert_eq!(seeds[1].name, "bar");
        assert_eq!(seeds[1].file_path, "src/b.rs");
        assert_eq!(seeds[1].qualified_name.as_deref(), Some("crate::bar"));
    }

    #[test]
    fn blast_caps_fanout_and_total() {
        let conn = setup_conn();
        let seed_f = insert_file(&conn, "src/seed.rs");
        let seed = insert_symbol(&conn, seed_f, "seed_fn", "crate::seed_fn");
        for i in 0..10 {
            let f = insert_file(&conn, &format!("src/c{i}.rs"));
            let c = insert_symbol(&conn, f, &format!("c{i}"), &format!("crate::c{i}"));
            insert_edge(&conn, c, f, seed, seed_f, "RESOLVED", "call_expr");
        }
        let packet = packet_with_symbol("src/seed.rs", "seed_fn", Some("crate::seed_fn"));
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        let blast = compute_blast(
            &conn,
            &seeds,
            1,
            3,
            BlastCaps {
                fanout_per_hop: 3,
                total_edges: 2,
            },
            &BlastAugment::silent(),
        )
        .unwrap();
        // total cap bites after fanout
        assert!(blast.edges.len() <= 2);
        assert!(
            blast
                .honesty_notes
                .iter()
                .any(|n| n.contains("cap") || n.contains("fan-out") || n.contains("fan"))
        );
    }

    /// `packet_with_symbol` for `src/seed.rs` with these symbols, compared with
    /// their previous version as given.
    fn compared_packet(symbols: &[(&str, Option<SymbolChange>)]) -> ImpactPacket {
        let mut packet = packet_with_symbol("src/seed.rs", "template", None);
        let template = packet.changes[0].symbols.clone().unwrap().remove(0);
        let current: Vec<Symbol> = symbols
            .iter()
            .map(|(name, _)| Symbol {
                name: (*name).to_string(),
                ..template.clone()
            })
            .collect();
        let symbol_changes = current
            .iter()
            .zip(symbols)
            .filter_map(|(symbol, (_, change))| Some((symbol_id(symbol), (*change)?)))
            .collect();
        packet.changes[0].symbols = Some(current);
        packet.change_basis.files = Some(BTreeMap::from([(
            PathBuf::from("src/seed.rs"),
            FileBasis {
                previous: PreviousContent::Unknown,
                other_on_disk: false,
                previous_symbols: None,
                comparison: SymbolComparison {
                    symbol_changes,
                    ..Default::default()
                },
            },
        )]));
        packet
    }

    /// Each symbol of `src/seed.rs` and each caller, in a file of its own name.
    fn graph(seeds: &[&str], calls: &[(&str, &str)]) -> Connection {
        let conn = setup_conn();
        let seed_file = insert_file(&conn, "src/seed.rs");
        let mut ids: HashMap<String, (i64, i64)> = HashMap::new();
        for name in seeds {
            let id = insert_symbol(&conn, seed_file, name, name);
            ids.insert((*name).to_string(), (id, seed_file));
        }
        for (caller, callee) in calls {
            let (caller_id, caller_file) = *ids.entry((*caller).to_string()).or_insert_with(|| {
                let file = insert_file(&conn, &format!("src/{caller}.rs"));
                (insert_symbol(&conn, file, caller, caller), file)
            });
            let (callee_id, callee_file) = ids[*callee];
            insert_edge(
                &conn,
                caller_id,
                caller_file,
                callee_id,
                callee_file,
                "RESOLVED",
                "call_expr",
            );
        }
        conn
    }

    fn blast_of(
        conn: &Connection,
        packet: &ImpactPacket,
        depth: u32,
        fanout: usize,
    ) -> BlastRadius {
        let seeds = resolve_seeds(packet, conn).unwrap();
        let caps = BlastCaps {
            fanout_per_hop: fanout,
            total_edges: 200,
        };
        compute_blast(conn, &seeds, depth, 3, caps, &BlastAugment::silent()).unwrap()
    }

    fn calls_at(blast: &BlastRadius, hop: u32) -> Vec<(&str, &str)> {
        blast
            .edges
            .iter()
            .filter(|e| e.hop == hop)
            .map(|e| (e.from_symbol.as_str(), e.to_symbol.as_str()))
            .collect()
    }

    fn callers_of_kept_and_edited() -> Connection {
        graph(
            &["edited", "kept", "odd"],
            &[
                ("a", "kept"),
                ("m", "kept"),
                ("y", "odd"),
                ("z", "edited"),
                ("z", "kept"),
            ],
        )
    }

    const COMPARED: [(&str, Option<SymbolChange>); 3] = [
        ("edited", Some(SymbolChange::Modified)),
        ("kept", Some(SymbolChange::Unchanged)),
        ("odd", None),
    ];

    #[test]
    fn blast_cap_keeps_callers_of_edited_and_unknown_symbols() {
        let conn = callers_of_kept_and_edited();
        let packet = compared_packet(&COMPARED);

        let blast = blast_of(&conn, &packet, 1, 2);
        assert_eq!(calls_at(&blast, 1), [("y", "odd"), ("z", "edited")]);
        assert_eq!(
            blast.honesty_notes,
            [
                "Hop 1 fan-out capped at 2 (had 5 edges after pair collapse); \
                 2 of 2 callers of edited or uncompared symbols shown"
            ]
        );
        let cut = blast_of(&conn, &packet, 1, 1);
        assert!(
            cut.honesty_notes[0]
                .ends_with("; 1 of 2 callers of edited or uncompared symbols shown")
        );

        // Another call of `z` adds no file to read, so it takes no place early.
        let three = blast_of(&conn, &packet, 1, 3);
        assert_eq!(
            calls_at(&three, 1),
            [("a", "kept"), ("y", "odd"), ("z", "edited")]
        );

        // Nothing that fits is dropped, and the files are read in the same order.
        let all = blast_of(&conn, &packet, 1, 50);
        assert_eq!(all.edges.len(), 5);
        assert_eq!(
            all.read_order(),
            ["src/y.rs", "src/z.rs", "src/a.rs", "src/m.rs"]
        );
        assert_eq!(
            all.must_touch_files,
            ["src/a.rs", "src/m.rs", "src/y.rs", "src/z.rs"]
        );
    }

    #[test]
    fn blast_files_of_direct_callers_lead_when_every_symbol_is_edited() {
        let conn = graph(&["edited"], &[("z", "edited"), ("a", "z")]);
        let blast = blast_of(&conn, &compared_packet(&COMPARED[..1]), 2, 50);
        assert_eq!(blast.read_order(), ["src/z.rs", "src/a.rs"]);
    }

    #[test]
    fn blast_cap_keeps_callers_from_other_files_first() {
        // `edited` is called from its own file, which sorts first, and by `z`.
        let conn = graph(
            &["edited", "kept"],
            &[("kept", "edited"), ("z", "edited"), ("a", "kept")],
        );
        let packet = compared_packet(&COMPARED[..2]);
        let blast = blast_of(&conn, &packet, 1, 1);
        assert_eq!(calls_at(&blast, 1), [("z", "edited")]);
        let two = blast_of(&conn, &packet, 1, 2);
        assert_eq!(calls_at(&two, 1), [("kept", "edited"), ("z", "edited")]);
    }

    #[test]
    fn blast_without_a_comparison_keeps_the_path_order() {
        let conn = callers_of_kept_and_edited();
        let packet = compared_packet(&[("edited", None), ("kept", None), ("odd", None)]);

        let blast = blast_of(&conn, &packet, 1, 2);
        assert_eq!(calls_at(&blast, 1), [("a", "kept"), ("m", "kept")]);
        assert_eq!(
            blast.honesty_notes,
            ["Hop 1 fan-out capped at 2 (had 5 edges after pair collapse)"]
        );
        assert!(blast.priority_files.is_empty());
    }

    #[test]
    fn blast_hop2_cap_keeps_callers_reached_through_an_edited_symbol() {
        let conn = graph(
            &["edited", "kept"],
            &[
                ("a", "kept"),
                ("z", "edited"),
                ("b1", "a"),
                ("b2", "a"),
                ("y2", "z"),
            ],
        );
        let packet = compared_packet(&COMPARED[..2]);

        let blast = blast_of(&conn, &packet, 2, 2);
        let mut hop2 = calls_at(&blast, 2);
        hop2.sort_unstable();
        assert_eq!(hop2, [("b1", "a"), ("y2", "z")]);
    }

    #[test]
    fn blast_test_mapping_join() {
        let conn = setup_conn();
        let seed_f = insert_file(&conn, "src/seed.rs");
        let test_f = insert_file(&conn, "tests/seed_test.rs");
        let seed = insert_symbol(&conn, seed_f, "seed_fn", "crate::seed_fn");
        let test_sym = insert_symbol(&conn, test_f, "test_seed", "crate::test_seed");
        conn.execute(
            "INSERT INTO test_mapping
             (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id,
              confidence, mapping_kind, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, 0.9, 'IMPORT', '2026-01-01T00:00:00Z')",
            rusqlite::params![test_sym, test_f, seed, seed_f],
        )
        .unwrap();

        let packet = packet_with_symbol("src/seed.rs", "seed_fn", Some("crate::seed_fn"));
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        let (coverage, hints) = populate_test_coverage(&conn, &seeds).unwrap();
        assert_eq!(coverage.len(), 1);
        assert_eq!(coverage[0].changed_symbol, "seed_fn");
        assert_eq!(coverage[0].covering_tests.len(), 1);
        assert_eq!(
            coverage[0].covering_tests[0].test_symbol.as_deref(),
            Some("test_seed")
        );
        assert!(hints.iter().any(|h| h.contains("test_seed")));
    }

    #[test]
    fn a_test_of_two_functions_of_one_name_is_listed_once() {
        let conn = setup_conn();
        let seed_f = insert_file(&conn, "src/seed.rs");
        let test_f = insert_file(&conn, "tests/seed_test.rs");
        let test_sym = insert_symbol(&conn, test_f, "test_seed", "crate::test_seed");
        let mut seeds = Vec::new();
        for qualified in ["crate::one::add", "crate::two::add"] {
            let symbol_id = insert_symbol(&conn, seed_f, "add", qualified);
            conn.execute(
                "INSERT INTO test_mapping
                 (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id,
                  confidence, mapping_kind, last_indexed_at)
                 VALUES (?1, ?2, ?3, ?4, 1.0, 'IMPORT', '2026-01-01T00:00:00Z')",
                rusqlite::params![test_sym, test_f, symbol_id, seed_f],
            )
            .unwrap();
            seeds.push(Seed {
                symbol_id,
                name: "add".into(),
                file_path: "src/seed.rs".into(),
                qualified_name: Some(qualified.into()),
                change: None,
            });
        }

        let (coverage, _) = populate_test_coverage(&conn, &seeds).unwrap();

        assert_eq!(coverage.len(), 1);
        assert_eq!(coverage[0].covering_tests.len(), 1);
    }

    #[test]
    fn blast_derive_structural_couplings_hop1_only() {
        let blast = BlastRadius {
            depth_requested: 2,
            depth_applied: 2,
            edges: vec![
                BlastEdge {
                    hop: 1,
                    direction: "caller".into(),
                    from_symbol: "a".into(),
                    from_file: "a.rs".into(),
                    to_symbol: "s".into(),
                    to_file: "s.rs".into(),
                    resolution_status: "RESOLVED".into(),
                    evidence: "call_expr".into(),
                    confidence: Some(1.0),
                    expandable: true,
                    confidence_class:
                        crate::impact::enrichment::edge_confidence::ConfidenceClass::Resolved,
                    callee_id: Some(1),
                    from_line: None,
                    to_edited: false,
                },
                BlastEdge {
                    hop: 2,
                    direction: "caller".into(),
                    from_symbol: "b".into(),
                    from_file: "b.rs".into(),
                    to_symbol: "a".into(),
                    to_file: "a.rs".into(),
                    resolution_status: "RESOLVED".into(),
                    evidence: "scip:ref".into(),
                    confidence: Some(1.0),
                    expandable: true,
                    confidence_class:
                        crate::impact::enrichment::edge_confidence::ConfidenceClass::ScipBound,
                    callee_id: None,
                    from_line: None,
                    to_edited: false,
                },
            ],
            ..Default::default()
        };
        let seed = |change| Seed {
            symbol_id: 1,
            name: "s".into(),
            file_path: "s.rs".into(),
            qualified_name: None,
            change,
        };
        let packet = ImpactPacket::default();
        for change in [
            None,
            Some(SymbolChange::Modified),
            Some(SymbolChange::Added),
        ] {
            let couplings = derive_structural_couplings(&blast, &[seed(change)], &packet);
            assert_eq!(couplings.len(), 1);
            assert_eq!(couplings[0].caller_symbol_name, "a");
        }
        let same = [seed(Some(SymbolChange::Unchanged))];
        assert!(derive_structural_couplings(&blast, &same, &packet).is_empty());

        // The old name of a removed function is no seed.
        let mut removed = blast;
        removed.edges[0].evidence = format!("{REMOVED_EVIDENCE}call_expr");
        assert_eq!(
            derive_structural_couplings(&removed, &same, &packet).len(),
            1
        );
    }

    #[test]
    fn blast_no_coupling_into_an_untouched_namesake_in_the_same_file() {
        let conn = setup_conn();
        let types = insert_file(&conn, "src/types.rs");
        let user = insert_file(&conn, "src/user.rs");
        let edited = insert_symbol(&conn, types, "new", "A::new");
        let same = insert_symbol(&conn, types, "new", "B::new");
        for (caller, callee) in [("calls_a", edited), ("calls_b", same)] {
            let id = insert_symbol(&conn, user, caller, caller);
            insert_edge(&conn, id, user, callee, types, "RESOLVED", "call_expr");
        }
        let seeds = [
            (edited, SymbolChange::Modified),
            (same, SymbolChange::Unchanged),
        ]
        .map(|(symbol_id, change)| Seed {
            symbol_id,
            name: "new".into(),
            file_path: "src/types.rs".into(),
            qualified_name: None,
            change: Some(change),
        });
        let blast = compute_blast(
            &conn,
            &seeds,
            1,
            3,
            BlastCaps::default(),
            &BlastAugment::silent(),
        )
        .unwrap();
        assert_eq!(blast.edges.len(), 2);
        let couplings = derive_structural_couplings(&blast, &seeds, &ImpactPacket::default());
        assert_eq!(couplings.len(), 1);
        assert_eq!(couplings[0].caller_symbol_name, "calls_a");
    }

    #[test]
    fn blast_no_coupling_into_a_file_of_which_only_the_tests_changed() {
        let conn = graph(&["edited"], &[("a", "edited")]);
        let mut packet = compared_packet(&[("edited", Some(SymbolChange::Modified))]);
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        let blast = blast_of(&conn, &packet, 1, 50);
        assert_eq!(
            derive_structural_couplings(&blast, &seeds, &packet).len(),
            1
        );

        for basis in packet.change_basis.files.as_mut().unwrap().values_mut() {
            basis.comparison.production_unchanged = true;
        }
        assert!(derive_structural_couplings(&blast, &seeds, &packet).is_empty());
        assert_eq!(blast.edges.len(), 1);
    }

    #[test]
    fn blast_cli_depth_clamp() {
        let mut depth = 1u32;
        let note = apply_cli_blast_depth(&mut depth, 3, Some(5));
        assert_eq!(depth, 2);
        assert!(note.unwrap().contains("clamped"));

        let mut depth = 1u32;
        let note = apply_cli_blast_depth(&mut depth, 3, Some(0));
        assert_eq!(depth, 1);
        assert!(note.is_some());
    }

    #[test]
    fn high_confidence_rules() {
        assert!(is_high_confidence("RESOLVED", "call_expr"));
        assert!(is_high_confidence("AMBIGUOUS", "scip:ref"));
        assert!(!is_high_confidence("AMBIGUOUS", "call_expr"));
        assert!(!is_high_confidence("UNRESOLVED", ""));
        assert!(!is_high_confidence("CAPPED", "call_expr"));
    }

    #[test]
    fn blast_edge_confidence_class_scip_and_ambiguous() {
        let conn = setup_conn();
        let seed_f = insert_file(&conn, "src/seed.rs");
        let a_f = insert_file(&conn, "src/a.rs");
        let s_f = insert_file(&conn, "src/scip_caller.rs");
        let seed = insert_symbol(&conn, seed_f, "seed_fn", "crate::seed_fn");
        let a = insert_symbol(&conn, a_f, "a_fn", "crate::a_fn");
        let sc = insert_symbol(&conn, s_f, "scip_fn", "crate::scip_fn");
        insert_edge(&conn, a, a_f, seed, seed_f, "AMBIGUOUS", "call_expr");
        insert_edge(&conn, sc, s_f, seed, seed_f, "RESOLVED", "scip:ref");

        let packet = packet_with_symbol("src/seed.rs", "seed_fn", Some("crate::seed_fn"));
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        let blast = compute_blast(
            &conn,
            &seeds,
            1,
            3,
            BlastCaps::default(),
            &BlastAugment::silent(),
        )
        .unwrap();

        let amb = blast
            .edges
            .iter()
            .find(|e| e.from_symbol == "a_fn")
            .expect("AMBIGUOUS edge");
        assert_eq!(
            amb.confidence_class,
            crate::impact::enrichment::edge_confidence::ConfidenceClass::Ambiguous
        );
        assert!(!amb.expandable);

        let scip = blast
            .edges
            .iter()
            .find(|e| e.from_symbol == "scip_fn")
            .expect("SCIP edge");
        assert_eq!(
            scip.confidence_class,
            crate::impact::enrichment::edge_confidence::ConfidenceClass::ScipBound
        );
        assert!(scip.expandable);

        assert_eq!(blast.confidence_summary.ambiguous, 1);
        assert_eq!(blast.confidence_summary.scip_bound, 1);
        assert_eq!(blast.confidence_summary.total, 2);
        assert_eq!(blast.confidence_summary.expandable, 1);
    }

    fn bound_seed(conn: &Connection, path: &str) -> Vec<Seed> {
        let file_id = insert_file(conn, path);
        let _symbol = insert_symbol(conn, file_id, "seed_fn", "crate::seed_fn");
        let packet = packet_with_symbol(path, "seed_fn", Some("crate::seed_fn"));
        resolve_seeds(&packet, conn).unwrap()
    }

    fn assert_notes_stable(blast: &BlastRadius) {
        let once = serde_json::to_vec(blast).unwrap();
        let twice = serde_json::to_vec(blast).unwrap();
        assert_eq!(once, twice);
        let notes = &blast.honesty_notes;
        assert!(notes.windows(2).all(|pair| pair[0] <= pair[1]));
        let unique = notes.iter().collect::<BTreeSet<_>>();
        assert_eq!(notes.len(), unique.len());
    }

    #[test]
    fn blast_honesty_empty_seeds_emit_only_no_seed_sentence() {
        let conn = setup_conn();
        let augment = BlastAugment::fixed(&[("rust-analyzer", false, false)]);
        let blast = compute_blast(&conn, &[], 1, 3, BlastCaps::default(), &augment).unwrap();
        assert_eq!(blast.honesty_notes, vec![NO_SEED_NOTE.to_string()]);
        assert!(blast.edges.is_empty());
        assert_notes_stable(&blast);
    }

    #[test]
    fn blast_honesty_bound_zero_edges_names_native_resolution() {
        let conn = setup_conn();
        let seeds = bound_seed(&conn, "src/seed.rs");
        let blast = compute_blast(
            &conn,
            &seeds,
            1,
            3,
            BlastCaps::default(),
            &BlastAugment::silent(),
        )
        .unwrap();
        assert!(blast.edges.is_empty());
        assert_eq!(blast.honesty_notes, vec![NO_CALLER_NOTE.to_string()]);
        let joined = blast.honesty_notes.join("\n");
        assert!(!joined.contains("thin neighborhood"));
        assert!(!joined.contains("--auto-scip"));
        assert_notes_stable(&blast);
    }

    #[test]
    fn blast_honesty_failed_rust_probe_does_not_suggest_auto_scip() {
        let conn = setup_conn();
        let seeds = bound_seed(&conn, "src/seed.rs");
        let augment = BlastAugment::fixed(&[("rust-analyzer", false, true)]);
        let blast = compute_blast(&conn, &seeds, 1, 3, BlastCaps::default(), &augment).unwrap();
        assert_eq!(
            blast.honesty_notes,
            vec![
                NO_CALLER_NOTE.to_string(),
                unavailable_sentence("Rust", "rust-analyzer"),
            ]
        );
        assert!(
            !blast
                .honesty_notes
                .iter()
                .any(|n| n.contains("--auto-scip"))
        );
        assert_notes_stable(&blast);
    }

    #[test]
    fn blast_honesty_capable_allowed_probe_names_opt_in() {
        let conn = setup_conn();
        let seeds = bound_seed(&conn, "src/seed.rs");
        let augment = BlastAugment::fixed(&[("rust-analyzer", true, true)]);
        let blast = compute_blast(&conn, &seeds, 1, 3, BlastCaps::default(), &augment).unwrap();
        assert_eq!(
            blast.honesty_notes,
            vec![opt_in_sentence("Rust"), NO_CALLER_NOTE.to_string(),]
        );
        assert_notes_stable(&blast);
    }

    #[test]
    fn blast_honesty_policy_block_omits_error_display() {
        let conn = setup_conn();
        let seeds = bound_seed(&conn, "src/seed.rs");
        let augment = BlastAugment::fixed(&[("rust-analyzer", true, false)]);
        let blast = compute_blast(&conn, &seeds, 1, 3, BlastCaps::default(), &augment).unwrap();
        let policy = policy_blocked_sentence("rust-analyzer");
        assert_eq!(
            blast.honesty_notes,
            vec![NO_CALLER_NOTE.to_string(), policy.clone()]
        );
        assert!(!policy.contains("config.toml"));
        assert!(!policy.contains("denied"));
        assert_notes_stable(&blast);
    }

    #[test]
    fn blast_honesty_resolved_edge_stays_when_probe_is_incapable() {
        let conn = setup_conn();
        let seed_f = insert_file(&conn, "src/seed.rs");
        let caller_f = insert_file(&conn, "src/caller.rs");
        let seed = insert_symbol(&conn, seed_f, "seed_fn", "crate::seed_fn");
        let caller = insert_symbol(&conn, caller_f, "caller_fn", "crate::caller_fn");
        insert_edge(
            &conn,
            caller,
            caller_f,
            seed,
            seed_f,
            "RESOLVED",
            "call_expr",
        );
        let packet = packet_with_symbol("src/seed.rs", "seed_fn", Some("crate::seed_fn"));
        let seeds = resolve_seeds(&packet, &conn).unwrap();
        let augment = BlastAugment::fixed(&[("rust-analyzer", false, false)]);
        let blast = compute_blast(&conn, &seeds, 1, 3, BlastCaps::default(), &augment).unwrap();
        assert_eq!(blast.edges.len(), 1);
        assert_eq!(blast.edges[0].resolution_status, "RESOLVED");
        assert_eq!(blast.edges[0].evidence, "call_expr");
        assert!(
            blast
                .honesty_notes
                .iter()
                .all(|note| !note.contains("capability probe"))
        );
        assert!(
            blast
                .honesty_notes
                .iter()
                .all(|note| !note.contains("not isolation"))
        );
        assert_notes_stable(&blast);
    }

    #[test]
    fn blast_honesty_duplicate_rust_seeds_emit_one_capability_note() {
        let conn = setup_conn();
        let seeds = [
            Seed {
                symbol_id: 1,
                name: "a_fn".into(),
                file_path: "src/a.rs".into(),
                qualified_name: Some("crate::a_fn".into()),
                change: None,
            },
            Seed {
                symbol_id: 2,
                name: "b_fn".into(),
                file_path: "src/b.rs".into(),
                qualified_name: Some("crate::b_fn".into()),
                change: None,
            },
        ];
        let augment = BlastAugment::fixed(&[]);
        let blast = compute_blast(&conn, &seeds, 1, 3, BlastCaps::default(), &augment).unwrap();
        let unavailable = blast
            .honesty_notes
            .iter()
            .filter(|note| note.contains("capability probe"))
            .count();
        assert_eq!(unavailable, 1);
        assert_notes_stable(&blast);
    }

    #[test]
    fn blast_honesty_skipped_seed_path_adds_no_capability_note() {
        let conn = setup_conn();
        let seeds = bound_seed(&conn, "tests/seed.rs");
        let augment = BlastAugment::fixed(&[("rust-analyzer", false, false)]);
        let blast = compute_blast(&conn, &seeds, 1, 3, BlastCaps::default(), &augment).unwrap();
        assert_eq!(blast.honesty_notes, vec![NO_CALLER_NOTE.to_string()]);
    }

    #[test]
    fn blast_honesty_lang_for_rel_path_matches_extension_table() {
        assert_eq!(
            blast_lang_for_rel_path("src/a.rs"),
            BlastPathClass::Wired {
                label: "Rust",
                exe: "rust-analyzer",
            }
        );
        assert_eq!(
            blast_lang_for_rel_path("web/app.tsx"),
            BlastPathClass::Wired {
                label: "TypeScript",
                exe: "scip-typescript",
            }
        );
        assert_eq!(
            blast_lang_for_rel_path("pkg/mod.pyi"),
            BlastPathClass::Wired {
                label: "Python",
                exe: "scip-python",
            }
        );
        assert_eq!(
            blast_lang_for_rel_path("cmd/main.go"),
            BlastPathClass::Unwired("SCIP indexer is not wired for Go.")
        );
        assert_eq!(
            blast_lang_for_rel_path("src/lib.hpp"),
            BlastPathClass::Unwired("SCIP indexer is not wired for C/C++.")
        );
        assert_eq!(
            blast_lang_for_rel_path("src/App.java"),
            BlastPathClass::Unwired("SCIP indexer is not wired for Java.")
        );
        assert_eq!(
            blast_lang_for_rel_path("src/App.kts"),
            BlastPathClass::Unwired("SCIP indexer is not wired for Kotlin.")
        );
        assert_eq!(
            blast_lang_for_rel_path("src/App.scala"),
            BlastPathClass::Unwired("SCIP indexer is not wired for Scala.")
        );
        assert_eq!(
            blast_lang_for_rel_path("src/App.cs"),
            BlastPathClass::Unwired("SCIP indexer is not wired for C#.")
        );
        assert_eq!(
            blast_lang_for_rel_path("src/App.fs"),
            BlastPathClass::Unwired("SCIP indexer is not wired for F#.")
        );
        assert_eq!(
            blast_lang_for_rel_path("web/index.php"),
            BlastPathClass::Unwired("SCIP indexer is not wired for PHP.")
        );
        assert_eq!(
            blast_lang_for_rel_path("lib/app.rb"),
            BlastPathClass::Unwired("SCIP indexer is not wired for Ruby.")
        );
        assert_eq!(
            blast_lang_for_rel_path("App/Main.swift"),
            BlastPathClass::Unwired("SCIP indexer is not wired for Swift.")
        );
        assert_eq!(
            blast_lang_for_rel_path("tests/fixtures/main.go"),
            BlastPathClass::Silent
        );
        assert_eq!(
            blast_lang_for_rel_path("vendor/lib.c"),
            BlastPathClass::Silent
        );
        assert_eq!(blast_lang_for_rel_path("README.md"), BlastPathClass::Silent);
    }
}
