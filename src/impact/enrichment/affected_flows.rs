//! Change-set affected HTTP flows over indexed `api_routes`.
//!
//! Probe-first statuses distinguish missing table / empty map / no change seeds /
//! unavailable from a genuine available scan. Match kinds prefer direct handler
//! binds over registration-file hits; blast mediation walks **`blast.edges` only**
//! (never bare `must_touch_*` name sets). `confidenceClass` is set only for
//! blast-mediated hits from the justifying edge (0117 vocabulary). A handler
//! written in place is matched by what its text calls (0857).

mod inline_handlers;

use crate::config::model::Config;
use crate::impact::enrichment::blast::{
    BlastAugment, BlastCaps, SeedLookup, compute_blast_with_removed, normalize_path, resolve_seeds,
};
use crate::impact::enrichment::edge_confidence::{ConfidenceClass, confidence_class};
use crate::impact::enrichment::{previous_version, removed_callers};
use crate::impact::packet::{
    AnalysisStatus, BlastEdge, BlastRadius, ChangedFile, ImpactPacket, PreviousContent,
    SymbolChange, primary_changes,
};
use crate::index::call_graph::{CallGraphState, call_graph_state};
use crate::index::derived_rows::{self, DerivedTable};
use crate::index::languages;
use crate::index::route_identity::{RouteKey, RouteRef, route_keys};
use inline_handlers::InlineCalls;
use miette::IntoDiagnostic;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

/// Cap on `flows` entries in a report.
pub const FLOWS_CAP: usize = 20;

/// Structural honesty note (always emitted when a report is built).
pub const HONESTY_NOTE: &str = "Registered HTTP routes only (api_routes); not distributed traces or CRG-style call-chain flows.";

/// Status vocabulary for change-set affected flows (no bare `"empty"`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AffectedFlowsStatus {
    Available,
    EmptyMap,
    MissingTable,
    NoChangeSeeds,
    Unavailable,
    /// The index may lack route rows: the listed flows are not all.
    Incomplete,
}

impl AffectedFlowsStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::EmptyMap => "empty_map",
            Self::MissingTable => "missing_table",
            Self::NoChangeSeeds => "no_change_seeds",
            Self::Unavailable => "unavailable",
            Self::Incomplete => "incomplete",
        }
    }
}

/// How a route was matched to the change set (priority order = enum order).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum MatchKind {
    HandlerSymbol,
    HandlerImplFile,
    RouteFile,
    BlastSymbol,
    InlineHandler,
    BlastFile,
}

impl MatchKind {
    /// Priority number (1 = strongest). Lower is better for sort/dedupe.
    pub fn priority(self) -> u8 {
        match self {
            Self::HandlerSymbol => 1,
            Self::HandlerImplFile => 2,
            Self::RouteFile => 3,
            Self::BlastSymbol => 4,
            Self::InlineHandler => 5,
            Self::BlastFile => 6,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::HandlerSymbol => "handler_symbol",
            Self::HandlerImplFile => "handler_impl_file",
            Self::RouteFile => "route_file",
            Self::BlastSymbol => "blast_symbol",
            Self::InlineHandler => "inline_handler",
            Self::BlastFile => "blast_file",
        }
    }
}

/// One affected HTTP flow (route registration touched by the change set).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AffectedFlowEntry {
    pub method: String,
    pub path_pattern: String,
    /// What the route is mounted under, when that is known (0889).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handler_symbol_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handler_file: Option<String>,
    pub framework: String,
    pub match_kind: MatchKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_confidence: Option<f64>,
    /// SCREAMING_SNAKE; only set for blast-mediated matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence_class: Option<ConfidenceClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

impl Eq for AffectedFlowEntry {}

/// Deterministic, budgeted affected-flows report for a change set.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AffectedFlowsReport {
    pub status: AffectedFlowsStatus,
    pub flow_count: usize,
    pub flow_capped: bool,
    pub flow_total: usize,
    pub flows: Vec<AffectedFlowEntry>,
    pub notes: Vec<String>,
}

/// Optional inputs for flow computation (staleness, etc.).
#[derive(Debug, Clone, Default)]
pub struct AffectedFlowsOpts {
    /// Packet/report HEAD hash; when set and index metadata differs, a
    /// staleness note is appended (read-only; no auto-refresh).
    pub head_hash: Option<String>,
}

impl AffectedFlowsReport {
    /// Empty unavailable report (no DB / soft-open failed).
    pub fn unavailable() -> Self {
        Self::with_status(AffectedFlowsStatus::Unavailable, Vec::new())
    }

    pub(crate) fn with_status(status: AffectedFlowsStatus, extra_notes: Vec<String>) -> Self {
        let mut notes = default_notes();
        notes.extend(extra_notes);
        notes.sort();
        notes.dedup();
        Self {
            status,
            flow_count: 0,
            flow_capped: false,
            flow_total: 0,
            flows: Vec::new(),
            notes,
        }
    }
}

fn default_notes() -> Vec<String> {
    vec![HONESTY_NOTE.to_string()]
}

/// Sort flows: matchKind priority asc, then method, pathPattern, framework, handler.
pub fn sort_affected_flows(flows: &mut [AffectedFlowEntry]) {
    flows.sort_by(flow_order);
}

fn flow_order(a: &AffectedFlowEntry, b: &AffectedFlowEntry) -> std::cmp::Ordering {
    a.match_kind
        .priority()
        .cmp(&b.match_kind.priority())
        .then_with(|| a.method.cmp(&b.method))
        .then_with(|| a.path_pattern.cmp(&b.path_pattern))
        .then_with(|| a.mount_prefix.cmp(&b.mount_prefix))
        .then_with(|| a.framework.cmp(&b.framework))
        .then_with(|| {
            a.handler_symbol_name
                .as_deref()
                .unwrap_or("")
                .cmp(b.handler_symbol_name.as_deref().unwrap_or(""))
        })
}

/// Probe `sqlite_master` for the `api_routes` table.
fn table_exists(conn: &Connection) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='api_routes'",
        [],
        |row| row.get::<_, i64>(0).map(|c| c > 0),
    )
}

/// COUNT(*) from `api_routes`. Err on query failure (not silent 0).
fn route_row_count(conn: &Connection) -> Result<i64, rusqlite::Error> {
    conn.query_row("SELECT COUNT(*) FROM api_routes", [], |row| row.get(0))
}

/// Optional staleness note when index HEAD differs from the provided head.
fn staleness_note(conn: &Connection, head_hash: Option<&str>) -> Option<String> {
    let packet_head = head_hash.filter(|h| !h.is_empty())?;
    let indexed_head: Option<String> = conn
        .query_row(
            "SELECT value FROM index_metadata WHERE key = 'head_hash'",
            [],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten();
    match indexed_head.as_deref() {
        Some(indexed) if indexed != packet_head => Some(format!(
            "api_routes may be stale: index head_hash ({indexed}) ≠ change head ({packet_head})"
        )),
        None => Some("api_routes staleness unknown: index_metadata.head_hash missing".to_string()),
        _ => None,
    }
}

fn collect_extra_notes(conn: &Connection, opts: &AffectedFlowsOpts) -> Vec<String> {
    let mut extra = Vec::new();
    if let Some(note) = staleness_note(conn, opts.head_hash.as_deref()) {
        extra.push(note);
    }
    extra
}

/// Shared probe prefix: missing_table / empty_map / unavailable-on-query-err,
/// else `None` (continue).
fn probe_table(conn: &Connection, opts: &AffectedFlowsOpts) -> Option<AffectedFlowsReport> {
    match table_exists(conn) {
        Err(e) => Some(AffectedFlowsReport::with_status(
            AffectedFlowsStatus::Unavailable,
            vec![format!(
                "api_routes probe failed (sqlite_master): {e}; not treating as missing_table"
            )],
        )),
        Ok(false) => Some(AffectedFlowsReport::with_status(
            AffectedFlowsStatus::MissingTable,
            collect_extra_notes(conn, opts),
        )),
        Ok(true) => match route_row_count(conn) {
            Err(e) => Some(AffectedFlowsReport::with_status(
                AffectedFlowsStatus::Unavailable,
                vec![format!(
                    "api_routes COUNT(*) failed: {e}; not treating as empty_map"
                )],
            )),
            Ok(0) => Some(AffectedFlowsReport::with_status(
                AffectedFlowsStatus::EmptyMap,
                collect_extra_notes(conn, opts),
            )),
            Ok(_) => None,
        },
    }
}

/// Indexed route row with resolved registration + optional impl file.
#[derive(Debug, Clone)]
struct RouteRow {
    method: String,
    path_pattern: String,
    mount_prefix: Option<String>,
    framework: String,
    handler_symbol_id: Option<i64>,
    handler_symbol_name: Option<String>,
    registration_file: String,
    /// Implementation file of `handler_symbol_id` via `project_symbols` (not registration).
    impl_file: Option<String>,
    route_confidence: Option<f64>,
    evidence: Option<String>,
}

/// Change-set seeds used for direct match kinds.
#[derive(Debug, Default)]
struct ChangeSeeds {
    files: BTreeSet<String>,
    symbol_ids: BTreeSet<i64>,
    /// (symbol_name, impl_file) pairs resolved from changed symbols.
    name_files: BTreeSet<(String, String)>,
    /// Bare symbol names from changed files (for null-id unique name+impl match).
    names: BTreeSet<String>,
}

fn load_routes(conn: &Connection) -> Result<Vec<RouteRow>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT ar.method, ar.path_pattern, ar.framework,
                ar.handler_symbol_id, ar.handler_symbol_name,
                pf.file_path, ar.route_confidence, ar.evidence,
                impl_pf.file_path, ar.mount_prefix
         FROM api_routes ar
         JOIN project_files pf ON ar.handler_file_id = pf.id
         LEFT JOIN project_symbols ps ON ar.handler_symbol_id = ps.id
         LEFT JOIN project_files impl_pf ON ps.file_id = impl_pf.id",
    )?;
    let rows = stmt.query_map([], |row| {
        let reg: String = row.get(5)?;
        let conf: Option<f64> = row.get(6)?;
        let evidence: Option<String> = row.get(7)?;
        let impl_path: Option<String> = row.get(8)?;
        Ok(RouteRow {
            method: row.get(0)?,
            path_pattern: row.get(1)?,
            mount_prefix: row.get(9)?,
            framework: row.get(2)?,
            handler_symbol_id: row.get(3)?,
            handler_symbol_name: row.get(4)?,
            registration_file: normalize_path(&reg),
            impl_file: impl_path.map(|p| normalize_path(&p)),
            route_confidence: conf,
            evidence,
        })
    })?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    // Deterministic load order for stable downstream processing.
    out.sort_by(|a, b| {
        a.method
            .cmp(&b.method)
            .then_with(|| a.path_pattern.cmp(&b.path_pattern))
            .then_with(|| a.mount_prefix.cmp(&b.mount_prefix))
            .then_with(|| a.framework.cmp(&b.framework))
            .then_with(|| {
                a.handler_symbol_name
                    .as_deref()
                    .unwrap_or("")
                    .cmp(b.handler_symbol_name.as_deref().unwrap_or(""))
            })
    });
    Ok(out)
}

/// Resolve change seeds from packet changes (file paths + bound symbol ids/names).
fn collect_change_seeds(
    conn: &Connection,
    changes: &[ChangedFile],
) -> Result<ChangeSeeds, rusqlite::Error> {
    let mut seeds = ChangeSeeds::default();
    let mut lookup = SeedLookup::new(conn, changes)?;

    for change in changes {
        let file_path = normalize_path(&change.path.to_string_lossy());
        if !file_path.is_empty() {
            seeds.files.insert(file_path.clone());
        }

        let Some(symbols) = change.symbols.as_ref() else {
            continue;
        };

        for symbol in symbols.iter().filter(|s| s.is_indexed()) {
            seeds.names.insert(symbol.name.clone());
            seeds
                .name_files
                .insert((symbol.name.clone(), file_path.clone()));

            let rows = lookup.rows(&file_path, symbol)?;
            seeds
                .symbol_ids
                .extend(rows.into_iter().map(|seed| seed.symbol_id));
        }
    }

    Ok(seeds)
}

/// Count project_symbols with given name (for uniqueness checks).
fn count_symbols_named(conn: &Connection, name: &str) -> Result<usize, rusqlite::Error> {
    conn.query_row(
        "SELECT COUNT(*) FROM project_symbols WHERE symbol_name = ?1",
        [name],
        |row| row.get::<_, i64>(0).map(|c| c as usize),
    )
}

/// True when `(name, file)` is a unique project_symbols bind (exactly one row).
fn unique_name_file(conn: &Connection, name: &str, file: &str) -> Result<bool, rusqlite::Error> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*)
         FROM project_symbols ps
         JOIN project_files pf ON ps.file_id = pf.id
         WHERE ps.symbol_name = ?1 AND pf.file_path = ?2",
        [name, file],
        |row| row.get(0),
    )?;
    Ok(n == 1)
}

/// Count handlers that share a given symbol name (for blast bare-name uniqueness).
fn handlers_with_name(routes: &[RouteRow], name: &str) -> usize {
    routes
        .iter()
        .filter(|r| r.handler_symbol_name.as_deref() == Some(name))
        .count()
}

/// Count handlers whose impl or registration file equals `file`.
fn handlers_in_file<'a>(routes: &'a [RouteRow], file: &str) -> Vec<&'a RouteRow> {
    routes
        .iter()
        .filter(|r| r.registration_file == file || r.impl_file.as_deref() == Some(file))
        .collect()
}

/// Candidate match with optional blast class/evidence.
#[derive(Debug, Clone)]
struct MatchCandidate {
    kind: MatchKind,
    confidence_class: Option<ConfidenceClass>,
    evidence: Option<String>,
    /// For blast ties: prefer higher collapse_priority edge.
    collapse_priority: u8,
}

impl MatchCandidate {
    fn direct(kind: MatchKind) -> Self {
        Self {
            kind,
            confidence_class: None,
            evidence: None,
            collapse_priority: 0,
        }
    }

    fn blast(kind: MatchKind, edge: &BlastEdge) -> Self {
        let class = if edge.confidence_class != ConfidenceClass::Unknown {
            edge.confidence_class
        } else {
            confidence_class(&edge.resolution_status, &edge.evidence)
        };
        let evidence = (!edge.evidence.is_empty()).then(|| capped_evidence(&edge.evidence));
        Self {
            kind,
            confidence_class: Some(class),
            evidence,
            collapse_priority: class.collapse_priority(),
        }
    }

    /// True if `self` is a better match than `other` for dedupe.
    fn better_than(&self, other: &Self, self_conf: Option<f64>, other_conf: Option<f64>) -> bool {
        let sp = self.kind.priority();
        let op = other.kind.priority();
        if sp != op {
            return sp < op;
        }
        // Same match kind: prefer higher blast collapse_priority.
        if self.collapse_priority != other.collapse_priority {
            return self.collapse_priority > other.collapse_priority;
        }
        // Higher route_confidence wins.
        let sc = self_conf.unwrap_or(0.0);
        let oc = other_conf.unwrap_or(0.0);
        if (sc - oc).abs() > f64::EPSILON {
            return sc > oc;
        }
        false
    }
}

/// Evidence cut for packet size.
fn capped_evidence(evidence: &str) -> String {
    if evidence.len() > 120 {
        format!("{}…", &evidence[..evidence.floor_char_boundary(119)])
    } else {
        evidence.to_string()
    }
}

fn handler_files(route: &RouteRow) -> BTreeSet<String> {
    let mut files = BTreeSet::new();
    files.insert(route.registration_file.clone());
    if let Some(ref impl_f) = route.impl_file {
        files.insert(impl_f.clone());
    }
    files
}

fn edge_symbol_matches_handler(edge: &BlastEdge, handler_name: &str) -> bool {
    edge.from_symbol == handler_name || edge.to_symbol == handler_name
}

fn edge_file_touches_handler(edge: &BlastEdge, route: &RouteRow) -> bool {
    let files = handler_files(route);
    files.contains(&normalize_path(&edge.from_file))
        || files.contains(&normalize_path(&edge.to_file))
}

/// Try blast_symbol: symbol on edge matches handler + file pairing constraint.
fn try_blast_symbol(
    route: &RouteRow,
    edges: &[BlastEdge],
    all_routes: &[RouteRow],
) -> Option<MatchCandidate> {
    let handler_name = route.handler_symbol_name.as_deref()?;
    let mut best: Option<MatchCandidate> = None;

    for edge in edges {
        if !edge_symbol_matches_handler(edge, handler_name) {
            continue;
        }

        let file_ok = edge_file_touches_handler(edge, route);
        if !file_ok {
            // Bare name alone: only if unique among handlers for that edge's file pair.
            let from_f = normalize_path(&edge.from_file);
            let to_f = normalize_path(&edge.to_file);
            let unique_for_pair = handlers_with_name(all_routes, handler_name) == 1
                && (handlers_in_file(all_routes, &from_f)
                    .iter()
                    .any(|r| r.handler_symbol_name.as_deref() == Some(handler_name))
                    || handlers_in_file(all_routes, &to_f)
                        .iter()
                        .any(|r| r.handler_symbol_name.as_deref() == Some(handler_name)));
            // Reject common bare-name FP: symbol name on unrelated edge files.
            if !unique_for_pair {
                continue;
            }
        }

        let cand = MatchCandidate::blast(MatchKind::BlastSymbol, edge);
        let take = match &best {
            None => true,
            Some(prev) => cand.collapse_priority > prev.collapse_priority,
        };
        if take {
            best = Some(cand);
        }
    }

    best
}

/// Try blast_file: edge file matches handler file + paired symbol is handler
/// (or unique handler in that file).
fn try_blast_file(
    route: &RouteRow,
    edges: &[BlastEdge],
    all_routes: &[RouteRow],
) -> Option<MatchCandidate> {
    let handler_name = route.handler_symbol_name.as_deref();
    let route_files = handler_files(route);
    let mut best: Option<MatchCandidate> = None;

    for edge in edges {
        let from_f = normalize_path(&edge.from_file);
        let to_f = normalize_path(&edge.to_file);
        let from_hit = route_files.contains(&from_f);
        let to_hit = route_files.contains(&to_f);
        if !from_hit && !to_hit {
            continue;
        }

        // Paired symbol is the handler, or unique handler in that file.
        let symbol_ok = match handler_name {
            Some(name) => {
                let from_sym = edge.from_symbol == name;
                let to_sym = edge.to_symbol == name;
                if from_sym || to_sym {
                    true
                } else {
                    // Unique handler in the matched file(s).
                    let mut ok = false;
                    if from_hit {
                        let hs = handlers_in_file(all_routes, &from_f);
                        ok = hs.len() == 1
                            && hs[0].method == route.method
                            && hs[0].path_pattern == route.path_pattern
                            && hs[0].framework == route.framework;
                    }
                    if !ok && to_hit {
                        let hs = handlers_in_file(all_routes, &to_f);
                        ok = hs.len() == 1
                            && hs[0].method == route.method
                            && hs[0].path_pattern == route.path_pattern
                            && hs[0].framework == route.framework;
                    }
                    ok
                }
            }
            None => {
                // No handler name: only unique handler in the matched file.
                let mut ok = false;
                if from_hit {
                    let hs = handlers_in_file(all_routes, &from_f);
                    ok = hs.len() == 1
                        && hs[0].method == route.method
                        && hs[0].path_pattern == route.path_pattern
                        && hs[0].framework == route.framework;
                }
                if !ok && to_hit {
                    let hs = handlers_in_file(all_routes, &to_f);
                    ok = hs.len() == 1
                        && hs[0].method == route.method
                        && hs[0].path_pattern == route.path_pattern
                        && hs[0].framework == route.framework;
                }
                ok
            }
        };

        if !symbol_ok {
            continue;
        }

        let cand = MatchCandidate::blast(MatchKind::BlastFile, edge);
        let take = match &best {
            None => true,
            Some(prev) => cand.collapse_priority > prev.collapse_priority,
        };
        if take {
            best = Some(cand);
        }
    }

    best
}

fn match_route(
    conn: &Connection,
    route: &RouteRow,
    seeds: &ChangeSeeds,
    blast: Option<&BlastRadius>,
    all_routes: &[RouteRow],
    inline: &InlineCalls,
) -> Result<Option<MatchCandidate>, rusqlite::Error> {
    // Priority 1: handler_symbol
    if let Some(hid) = route.handler_symbol_id {
        if seeds.symbol_ids.contains(&hid) {
            return Ok(Some(MatchCandidate::direct(MatchKind::HandlerSymbol)));
        }
    } else if let Some(ref name) = route.handler_symbol_name {
        // Null id: name + impl file unique match via project_symbols only
        // (never registration file / handler_file_id).
        for (seed_name, seed_file) in &seeds.name_files {
            if seed_name != name {
                continue;
            }
            if unique_name_file(conn, name, seed_file)? {
                // Confirm the name is not massively ambiguous project-wide without
                // the file bind — uniqueness of (name, file) is the gate.
                let _ = count_symbols_named(conn, name)?;
                return Ok(Some(MatchCandidate::direct(MatchKind::HandlerSymbol)));
            }
        }
    }

    // Priority 2: handler_impl_file
    if let Some(ref impl_f) = route.impl_file
        && seeds.files.contains(impl_f)
    {
        return Ok(Some(MatchCandidate::direct(MatchKind::HandlerImplFile)));
    }

    // Priority 3: route_file (registration)
    if seeds.files.contains(&route.registration_file) {
        return Ok(Some(MatchCandidate::direct(MatchKind::RouteFile)));
    }

    // Priority 4–6: blast edges and uses (never must_touch_*)
    if let Some(br) = blast
        && let Some(c) = try_blast_symbol(route, &br.edges, all_routes)
    {
        return Ok(Some(c));
    }
    if let Some(c) = inline.match_route(route) {
        return Ok(Some(c));
    }
    if let Some(br) = blast
        && let Some(c) = try_blast_file(route, &br.edges, all_routes)
    {
        return Ok(Some(c));
    }

    Ok(None)
}

fn entry_from_route(route: &RouteRow, cand: MatchCandidate) -> AffectedFlowEntry {
    // Prefer impl file for display; fall back to registration.
    let handler_file = route
        .impl_file
        .clone()
        .or_else(|| Some(route.registration_file.clone()));
    AffectedFlowEntry {
        method: route.method.clone(),
        path_pattern: route.path_pattern.clone(),
        mount_prefix: route
            .mount_prefix
            .clone()
            .filter(|prefix| !prefix.is_empty()),
        handler_symbol_name: route.handler_symbol_name.clone(),
        handler_file,
        framework: route.framework.clone(),
        match_kind: cand.kind,
        route_confidence: route.route_confidence,
        confidence_class: cand.confidence_class,
        evidence: cand.evidence.or_else(|| {
            // Prefer short route evidence only for direct matches when present.
            if matches!(
                cand.kind,
                MatchKind::HandlerSymbol | MatchKind::HandlerImplFile | MatchKind::RouteFile
            ) {
                route.evidence.clone().and_then(|e| {
                    if e.is_empty() {
                        None
                    } else {
                        Some(capped_evidence(&e))
                    }
                })
            } else {
                None
            }
        }),
    }
}

/// One matched registration. `compiled`: its file is a script listed under the
/// TypeScript file of the key.
struct Matched {
    key: RouteKey,
    compiled: bool,
    entry: AffectedFlowEntry,
    cand: MatchCandidate,
}

/// The best match of each route, in the order of the report.
fn dedupe_keep_best(entries: Vec<Matched>) -> Vec<(RouteKey, AffectedFlowEntry)> {
    let mut best: HashMap<RouteKey, Matched> = HashMap::new();

    for found in entries {
        match best.get(&found.key) {
            None => {
                best.insert(found.key.clone(), found);
            }
            Some(prev) => {
                let (entry, cand) = (&found.entry, &found.cand);
                let (prev_entry, prev_cand) = (&prev.entry, &prev.cand);
                let better = cand.better_than(
                    prev_cand,
                    entry.route_confidence,
                    prev_entry.route_confidence,
                );
                // Tie-break: lex lower handler name wins when still equal.
                let take = if found.compiled != prev.compiled {
                    prev.compiled
                } else if better {
                    true
                } else if cand.kind.priority() == prev_cand.kind.priority()
                    && cand.collapse_priority == prev_cand.collapse_priority
                    && (entry.route_confidence.unwrap_or(0.0)
                        - prev_entry.route_confidence.unwrap_or(0.0))
                    .abs()
                        < f64::EPSILON
                {
                    entry.handler_symbol_name.as_deref().unwrap_or("")
                        < prev_entry.handler_symbol_name.as_deref().unwrap_or("")
                } else {
                    false
                };
                if take {
                    best.insert(found.key.clone(), found);
                }
            }
        }
    }

    let mut out: Vec<(RouteKey, AffectedFlowEntry)> = best
        .into_values()
        .map(|found| (found.key, found.entry))
        .collect();
    // The key last: flows that look the same keep the order of their files.
    out.sort_by(|a, b| flow_order(&a.1, &b.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// Outcome of uncapped route matching (before report packaging / [`FLOWS_CAP`]).
enum MatchOutcome {
    /// Probe/seed/load short-circuit (status-bearing report, zero matches).
    Early(AffectedFlowsReport),
    /// Successful available scan with full deduped flows (uncapped).
    Matched(Vec<(RouteKey, AffectedFlowEntry)>),
}

/// Shared match path used by report payloads and filter consumers.
///
/// Does **not** apply [`FLOWS_CAP`]. Report builders truncate; filter helpers keep
/// the full key set so registration-file edits with 50+ routes are not silently
/// dropped from `endpoints --changed`.
fn match_affected_flows_uncapped(
    conn: &Connection,
    changes: &[ChangedFile],
    blast: Option<&BlastRadius>,
    opts: &AffectedFlowsOpts,
    packet: Option<&ImpactPacket>,
) -> miette::Result<MatchOutcome> {
    if let Some(early) = probe_table(conn, opts) {
        return Ok(MatchOutcome::Early(early));
    }

    let seeds = match collect_change_seeds(conn, changes) {
        Ok(s) => s,
        Err(e) => {
            return Ok(MatchOutcome::Early(AffectedFlowsReport::with_status(
                AffectedFlowsStatus::Unavailable,
                vec![format!(
                    "change-seed resolution failed: {e}; not inventing flow matches"
                )],
            )));
        }
    };

    // no_change_seeds: no non-empty change set (no files at all).
    if seeds.files.is_empty() && changes.is_empty() {
        return Ok(MatchOutcome::Early(AffectedFlowsReport::with_status(
            AffectedFlowsStatus::NoChangeSeeds,
            collect_extra_notes(conn, opts),
        )));
    }
    // Also treat changes present but all empty paths as no seeds.
    if seeds.files.is_empty() {
        return Ok(MatchOutcome::Early(AffectedFlowsReport::with_status(
            AffectedFlowsStatus::NoChangeSeeds,
            collect_extra_notes(conn, opts),
        )));
    }

    let routes = match load_routes(conn) {
        Ok(r) => r,
        Err(e) => {
            return Ok(MatchOutcome::Early(AffectedFlowsReport::with_status(
                AffectedFlowsStatus::Unavailable,
                vec![format!(
                    "api_routes load failed: {e}; not inventing flow matches"
                )],
            )));
        }
    };

    let edges = blast.map_or(&[][..], |br| br.edges.as_slice());
    let inline = match InlineCalls::load(conn, &routes, changes, packet, edges) {
        Ok(calls) => calls,
        Err(e) => {
            return Ok(MatchOutcome::Early(AffectedFlowsReport::with_status(
                AffectedFlowsStatus::Unavailable,
                vec![format!(
                    "inline handler match failed: {e}; not inventing flow matches"
                )],
            )));
        }
    };

    let refs: Vec<RouteRef<'_>> = routes
        .iter()
        .map(|route| RouteRef {
            method: &route.method,
            path: &route.path_pattern,
            prefix: route.mount_prefix.as_deref(),
            framework: &route.framework,
            file: Some(&route.registration_file),
        })
        .collect();
    let mut matched: Vec<Matched> = Vec::new();
    for (route, key) in routes.iter().zip(route_keys(&refs)) {
        match match_route(conn, route, &seeds, blast, &routes, &inline) {
            Ok(Some(cand)) => {
                matched.push(Matched {
                    compiled: key.3.as_deref() != Some(route.registration_file.as_str()),
                    entry: entry_from_route(route, cand.clone()),
                    key,
                    cand,
                });
            }
            Ok(None) => {}
            Err(e) => {
                return Ok(MatchOutcome::Early(AffectedFlowsReport::with_status(
                    AffectedFlowsStatus::Unavailable,
                    vec![format!(
                        "route match failed: {e}; not inventing partial flow results"
                    )],
                )));
            }
        }
    }

    Ok(MatchOutcome::Matched(dedupe_keep_best(matched)))
}

/// Full deduped match set of [`RouteKey`]s **before** [`FLOWS_CAP`]
/// truncate — for filter consumers such as `endpoints --changed`.
///
/// Report payloads (impact / PR / change-context) still use
/// [`compute_affected_flows`], which caps `flows` at [`FLOWS_CAP`].
///
/// **Honest empty filter:** `empty_map`, `missing_table`, and `no_change_seeds`
/// yield `Ok(empty)`. **`unavailable` (probe/load/match fault) returns `Err`**
/// so filter callers cannot present a false "no endpoints changed" after a
/// matching failure. Soft-open report builders should keep using
/// [`compute_affected_flows`] / [`compute_pr_affected_flows_soft`].
pub(crate) fn match_affected_route_keys(
    conn: &Connection,
    packet: &ImpactPacket,
    opts: &AffectedFlowsOpts,
) -> miette::Result<HashSet<RouteKey>> {
    let blast = packet.blast_radius.as_ref();
    match match_affected_flows_uncapped(conn, &packet.changes, blast, opts, Some(packet))? {
        MatchOutcome::Early(report) => {
            if report.status == AffectedFlowsStatus::Unavailable {
                let detail = if report.notes.is_empty() {
                    "affected route matching unavailable".to_string()
                } else {
                    report.notes.join("; ")
                };
                return Err(miette::miette!(
                    "failed to match affected routes for --changed: {detail}"
                ));
            }
            // empty_map / missing_table / no_change_seeds → honest empty filter
            Ok(HashSet::new())
        }
        MatchOutcome::Matched(flows) => Ok(flows.into_iter().map(|(key, _)| key).collect()),
    }
}

/// Gives a working-tree packet what the matches need: how each symbol changed,
/// and the blast radius, as `change-context` computes them. A store without the
/// call tables gets none; a failure with them is an error, so that no caller
/// reports "nothing affected" after it.
pub(crate) fn attach_route_blast(
    conn: &Connection,
    project_root: &Path,
    config: &Config,
    packet: &mut ImpactPacket,
) -> miette::Result<()> {
    previous_version::load(project_root, packet);
    let tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN
             ('project_symbols', 'structural_edges', 'file_uses', 'file_bindings')",
            [],
            |row| row.get(0),
        )
        .into_diagnostic()?;
    if tables < 4 {
        return Ok(());
    }
    let blast = resolve_seeds(packet, conn).and_then(|seeds| {
        let removed = removed_callers::find(conn, project_root, packet)?;
        packet
            .change_basis
            .removed_imports
            .clone_from(&removed.imports);
        compute_blast_with_removed(
            conn,
            &seeds,
            &removed,
            config.impact.blast_depth.max(1),
            config.impact.blast_depth_max,
            BlastCaps {
                fanout_per_hop: config.impact.blast_fanout_per_hop,
                total_edges: config.impact.blast_total_edges,
            },
            // Its notes are not used here, so no program is asked for them.
            &BlastAugment::silent(),
        )
    });
    let blast = blast.map_err(|e| miette::miette!("failed to compute the blast radius: {e}"))?;
    packet.set_blast_radius(Some(blast));
    Ok(())
}

/// The flows of a commit range for `scan --pr`: the matches and blast radius of
/// `change-context`, from a packet of the range. Reads the store only.
pub(crate) fn compute_range_affected_flows(
    conn: &Connection,
    project_root: &Path,
    config: &Config,
    packet: &mut ImpactPacket,
) -> AffectedFlowsReport {
    let unavailable = |note: String| {
        AffectedFlowsReport::with_status(AffectedFlowsStatus::Unavailable, vec![note])
    };
    if let Err(e) = attach_route_blast(conn, project_root, config, packet) {
        return unavailable(format!("callers could not be read: {e}"));
    }
    let opts = AffectedFlowsOpts {
        head_hash: packet.head_hash.clone(),
    };
    match compute_packet_affected_flows(conn, packet, &opts) {
        Ok(report) => mark_unread_range(conn, project_root, packet, report),
        Err(e) => unavailable(format!("affected_flows compute failed: {e}")),
    }
}

/// For a commit range: a report built without the symbols or the callers of the
/// change is `incomplete`, so that no count of 0 reads as all-clear.
pub(crate) fn mark_unread_range(
    conn: &Connection,
    project_root: &Path,
    packet: &ImpactPacket,
    mut report: AffectedFlowsReport,
) -> AffectedFlowsReport {
    if !matches!(
        report.status,
        AffectedFlowsStatus::Available | AffectedFlowsStatus::EmptyMap
    ) {
        return report;
    }
    let mut notes = Vec::new();
    if packet.change_basis.base_commit.is_none() {
        notes.push("The merge base of the range was not found.".to_string());
    }
    let mut has_code_change = false;
    for change in primary_changes(&packet.changes) {
        let unread = matches!(
            change.analysis_status.symbols,
            AnalysisStatus::ReadFailed | AnalysisStatus::ExtractionFailed
        ) && !project_root.join(&change.path).is_dir();
        let code = change.symbols.as_ref().is_some_and(|s| !s.is_empty());
        // The run reads the files on disk, which can differ from the range head.
        // A deleted file has no symbols now; its name says whether it is code.
        let code_file = change.symbols.is_some()
            || (change.status == "Deleted"
                && matches!(languages::parse_symbols(&change.path, ""), Ok(Some(_))));
        let not_compared = code_file
            && packet
                .change_basis
                .files
                .as_ref()
                .and_then(|files| files.get(&change.path))
                .is_some_and(|basis| {
                    basis.other_on_disk
                        || (basis.previous == PreviousContent::Unknown && change.status != "Added")
                });
        if unread || not_compared {
            notes.push(format!(
                "Symbols of {} could not be read as the range has them.",
                change.path.display()
            ));
        }
        has_code_change |= code || change.status == "Deleted";
    }
    if has_code_change && !call_graph_is_whole(conn) {
        notes.push(
            "Callers may be missing: the call graph is absent or incomplete. Run `ledgerful index --analyze-graph`."
                .to_string(),
        );
    }
    if !notes.is_empty() {
        report.status = AffectedFlowsStatus::Incomplete;
        report.notes.extend(notes);
        report.notes.sort();
        report.notes.dedup();
    }
    report
}

fn call_graph_is_whole(conn: &Connection) -> bool {
    let has_rows = |sql: &str| {
        conn.query_row(sql, [], |row| row.get::<_, bool>(0))
            .unwrap_or(false)
    };
    match call_graph_state(conn) {
        Ok(CallGraphState::Complete) => true,
        Ok(CallGraphState::NeverBuilt) => {
            has_rows("SELECT EXISTS(SELECT 1 FROM structural_edges)")
                || has_rows("SELECT EXISTS(SELECT 1 FROM file_uses)")
        }
        Ok(CallGraphState::Incomplete) | Err(_) => false,
    }
}

/// Compute affected HTTP flows for a change set.
///
/// Probe-first: returns honest status reports rather than inventing empty maps.
/// Blast is optional — kinds 1–3 still run when blast is `None` or empty.
///
/// Returns `Ok` with a status-bearing report for all probe outcomes. Callers that
/// lack a connection should use [`AffectedFlowsReport::unavailable`] directly.
///
/// **Cap:** `flows` is truncated to [`FLOWS_CAP`] for report payloads. Filter
/// consumers that need every matched route should use
/// [`match_affected_route_keys`] instead.
pub fn compute_affected_flows(
    conn: &Connection,
    changes: &[ChangedFile],
    blast: Option<&BlastRadius>,
    opts: &AffectedFlowsOpts,
) -> miette::Result<AffectedFlowsReport> {
    compute_ranked(conn, changes, blast, opts, None)
}

/// [`compute_affected_flows`] for a whole packet. It knows which functions were
/// edited: a list cut at [`FLOWS_CAP`] keeps their routes.
pub(crate) fn compute_packet_affected_flows(
    conn: &Connection,
    packet: &ImpactPacket,
    opts: &AffectedFlowsOpts,
) -> miette::Result<AffectedFlowsReport> {
    let blast = packet.blast_radius.as_ref();
    compute_ranked(conn, &packet.changes, blast, opts, Some(packet))
}

fn compute_ranked(
    conn: &Connection,
    changes: &[ChangedFile],
    blast: Option<&BlastRadius>,
    opts: &AffectedFlowsOpts,
    packet: Option<&ImpactPacket>,
) -> miette::Result<AffectedFlowsReport> {
    match match_affected_flows_uncapped(conn, changes, blast, opts, packet)? {
        MatchOutcome::Early(report) => Ok(mark_incomplete(conn, report)),
        MatchOutcome::Matched(flows) => {
            let mut flows: Vec<AffectedFlowEntry> =
                flows.into_iter().map(|(_, flow)| flow).collect();
            let flow_total = flows.len();
            let flow_capped = flow_total > FLOWS_CAP;
            if let Some(packet) = packet.filter(|_| flow_capped) {
                let edited = EditedSymbols::of(packet);
                flows.sort_by_cached_key(|flow| edited.rank(flow));
            }
            flows.truncate(FLOWS_CAP);
            let flow_count = flows.len();

            let mut notes = default_notes();
            notes.extend(collect_extra_notes(conn, opts));
            notes.sort();
            notes.dedup();

            Ok(mark_incomplete(
                conn,
                AffectedFlowsReport {
                    status: AffectedFlowsStatus::Available,
                    flow_count,
                    flow_capped,
                    flow_total,
                    flows,
                    notes,
                },
            ))
        }
    }
}

/// The symbols this change edited or removed, and the functions seen to call them.
/// Empty when nothing was compared: every route then ranks the same.
pub(crate) struct EditedSymbols {
    edited: BTreeSet<(String, String)>,
    callers: BTreeSet<(String, String)>,
}

impl EditedSymbols {
    pub(crate) fn of(impact: &ImpactPacket) -> Self {
        let path_of = |path: &str| crate::impact::path_class::normalize_path(path);
        let mut edited = BTreeSet::new();
        for change in primary_changes(&impact.changes) {
            let now = change.symbols.iter().flatten().filter(|symbol| {
                symbol.is_indexed()
                    && matches!(
                        impact.symbol_change(change, symbol),
                        Some(SymbolChange::Modified | SymbolChange::Added)
                    )
            });
            let gone = impact.symbol_comparison(change).into_iter().flat_map(|c| {
                let callables = c.removed_callables.iter().chain(&c.moved_callables);
                // A call that still makes an object leads to the class.
                callables.chain(&c.removed_classes).chain(&c.moved_classes)
            });
            let names: Vec<&String> = now.chain(gone).map(|symbol| &symbol.name).collect();
            // The index can still know a renamed file by its old path.
            for path in std::iter::once(&change.path).chain(&change.old_path) {
                let path = path_of(&path.to_string_lossy());
                edited.extend(names.iter().map(|name| (path.clone(), (*name).clone())));
            }
        }
        let callers = impact
            .blast_radius
            .iter()
            .flat_map(|blast| &blast.edges)
            .filter(|edge| edited.contains(&(path_of(&edge.to_file), edge.to_symbol.clone())))
            .map(|edge| (path_of(&edge.from_file), edge.from_symbol.clone()))
            .collect();
        Self { edited, callers }
    }

    /// 0: the handler was edited or removed; 1: it calls an edited function, or
    /// is written in place and calls toward one; 2: the rest.
    pub(crate) fn rank(&self, flow: &AffectedFlowEntry) -> u8 {
        // Such a handler has no name to look up.
        if flow.match_kind == MatchKind::InlineHandler && !self.edited.is_empty() {
            return 1;
        }
        let (Some(file), Some(name)) = (&flow.handler_file, &flow.handler_symbol_name) else {
            return 2;
        };
        let name = name.rsplit([':', '.']).next().unwrap_or(name);
        let key = (
            crate::impact::path_class::normalize_path(file),
            name.to_string(),
        );
        if self.edited.contains(&key) {
            0
        } else if self.callers.contains(&key) {
            1
        } else {
            2
        }
    }
}

/// `available` and `empty_map` say that no flow is left out. With route rows
/// missing that is not known.
fn mark_incomplete(conn: &Connection, mut report: AffectedFlowsReport) -> AffectedFlowsReport {
    if matches!(
        report.status,
        AffectedFlowsStatus::Available | AffectedFlowsStatus::EmptyMap
    ) && let Some(note) = derived_rows::note(conn, &[DerivedTable::ApiRoutes])
    {
        report.status = AffectedFlowsStatus::Incomplete;
        report.notes.push(note);
        report.notes.sort();
    }
    report
}

/// Soft-open helper for PR path: existence-check only, never creates state.
pub fn compute_pr_affected_flows_soft(
    conn: Option<&Connection>,
    changes: &[ChangedFile],
    blast: Option<&BlastRadius>,
    opts: &AffectedFlowsOpts,
) -> AffectedFlowsReport {
    match conn {
        None => AffectedFlowsReport::unavailable(),
        Some(c) => compute_affected_flows(c, changes, blast, opts).unwrap_or_else(|e| {
            AffectedFlowsReport::with_status(
                AffectedFlowsStatus::Unavailable,
                vec![format!("affected_flows compute failed: {e}")],
            )
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::impact::packet::{BlastEdge, BlastRadius, ChangedFile, FileAnalysisStatus};
    use crate::index::symbols::{Symbol, SymbolKind};
    use crate::state::migrations::get_migrations;
    use rusqlite::Connection;
    use std::path::PathBuf;

    fn setup_conn() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        conn
    }

    fn bare_conn() -> Connection {
        Connection::open_in_memory().unwrap()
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

    #[allow(clippy::too_many_arguments)]
    fn insert_route(
        conn: &Connection,
        method: &str,
        path: &str,
        handler_sym_id: Option<i64>,
        handler_name: Option<&str>,
        handler_file_id: i64,
        framework: &str,
        confidence: f64,
    ) {
        conn.execute(
            "INSERT INTO api_routes
             (method, path_pattern, handler_symbol_id, handler_symbol_name, handler_file_id,
              framework, route_source, is_dynamic, route_confidence, evidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'DECORATOR', 0, ?7, 'test', '2026-01-01T00:00:00Z')",
            rusqlite::params![
                method,
                path,
                handler_sym_id,
                handler_name,
                handler_file_id,
                framework,
                confidence
            ],
        )
        .unwrap();
    }

    fn change_with_symbol(path: &str, name: &str, qn: Option<&str>) -> ChangedFile {
        ChangedFile {
            path: PathBuf::from(path),
            status: "Modified".to_string(),
            old_path: None,
            is_staged: false,
            symbols: Some(vec![Symbol {
                name: name.to_string(),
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
                metadata: Default::default(),
            }]),
            imports: None,
            runtime_usage: None,
            analysis_status: FileAnalysisStatus::default(),
            analysis_warnings: Vec::new(),
            api_routes: Vec::new(),
            data_models: Vec::new(),
            ci_gates: Vec::new(),
        }
    }

    fn change_file_only(path: &str) -> ChangedFile {
        ChangedFile {
            path: PathBuf::from(path),
            status: "Modified".to_string(),
            old_path: None,
            is_staged: false,
            symbols: None,
            imports: None,
            runtime_usage: None,
            analysis_status: FileAnalysisStatus::default(),
            analysis_warnings: Vec::new(),
            api_routes: Vec::new(),
            data_models: Vec::new(),
            ci_gates: Vec::new(),
        }
    }

    fn blast_edge(
        from_sym: &str,
        from_file: &str,
        to_sym: &str,
        to_file: &str,
        status: &str,
        evidence: &str,
    ) -> BlastEdge {
        let class = confidence_class(status, evidence);
        BlastEdge {
            hop: 1,
            direction: "caller".to_string(),
            from_symbol: from_sym.to_string(),
            from_file: from_file.to_string(),
            to_symbol: to_sym.to_string(),
            to_file: to_file.to_string(),
            resolution_status: status.to_string(),
            evidence: evidence.to_string(),
            confidence: Some(0.9),
            expandable: matches!(
                class,
                ConfidenceClass::ScipBound | ConfidenceClass::Resolved
            ),
            confidence_class: class,
            callee_id: None,
            from_line: None,
            to_edited: false,
        }
    }

    fn packet_of(changes: &[ChangedFile]) -> ImpactPacket {
        ImpactPacket {
            changes: changes.to_vec(),
            ..ImpactPacket::default()
        }
    }

    /// A route of `file` with the handler `text` written in place.
    fn insert_inline(conn: &Connection, path: &str, file: i64, text: &str) {
        conn.execute(
            "INSERT INTO api_routes
             (method, path_pattern, handler_symbol_name, handler_file_id, framework,
              route_source, is_dynamic, route_confidence, evidence, last_indexed_at)
             VALUES ('GET', ?1, 'anonymous', ?2, 'express', 'APP_METHOD', 1, 0.5, ?3,
                     '2026-01-01T00:00:00Z')",
            rusqlite::params![path, file, format!("app.get(\"{path}\", {text})")],
        )
        .unwrap();
    }

    fn insert_use(conn: &Connection, file: i64, callee: i64, evidence: &str) {
        conn.execute(
            "INSERT INTO file_uses (file_id, callee_symbol_id, is_call, line, evidence)
             VALUES (?1, ?2, 1, 1, ?3)",
            rusqlite::params![file, callee, evidence],
        )
        .unwrap();
    }

    /// `greet` (edited), `other` (not edited) and `mid` of `src/user.ts`.
    fn inline_symbols(conn: &Connection) -> (i64, i64, i64) {
        let user = insert_file(conn, "src/user.ts");
        (
            insert_symbol(conn, user, "greet", "greet"),
            insert_symbol(conn, user, "other", "other"),
            insert_symbol(conn, user, "mid", "mid"),
        )
    }

    fn listed(report: &AffectedFlowsReport) -> Vec<&str> {
        report
            .flows
            .iter()
            .map(|flow| flow.path_pattern.as_str())
            .collect()
    }

    fn greet_report(conn: &Connection, blast: Option<&BlastRadius>) -> AffectedFlowsReport {
        let changes = [change_with_symbol("src/user.ts", "greet", None)];
        compute_affected_flows(conn, &changes, blast, &AffectedFlowsOpts::default()).unwrap()
    }

    #[test]
    fn inline_handler_matches_a_whole_call_of_a_used_name() {
        let conn = setup_conn();
        let (greet, other, _) = inline_symbols(&conn);
        let server = insert_file(&conn, "src/server.ts");
        insert_use(&conn, server, greet, "call_expr:greet()");
        insert_use(&conn, server, other, "call_expr:other()");
        for (path, handler) in [
            ("/inline", "(req, res) => res.send(greet(\"a\"))"),
            (
                "/block",
                "async function (req, res) { const x = greet(1); }",
            ),
            ("/wrap", "asyncHandler(async (req, res) => { greet(); })"),
            ("/template", "(req, res) => res.send(`x ${greet()}`)"),
            ("/other", "(req, res) => res.send(other(\"a\"))"),
            ("/string", "(req, res) => res.send(\"greet()\")"),
            (
                "/comment",
                "(req, res) => {\n  // greet()\n  /* greet() */\n}",
            ),
            ("/longer", "(req, res) => res.send(greetAll(), agreet())"),
            ("/method", "(req, res) => res.send(db.greet())"),
            ("/name", "(req, res) => res.send([1].map(greet))"),
        ] {
            insert_inline(&conn, path, server, handler);
        }

        let report = greet_report(&conn, None);
        assert_eq!(listed(&report), ["/block", "/inline", "/template", "/wrap"]);
        for flow in &report.flows {
            assert_eq!(flow.match_kind, MatchKind::InlineHandler);
            assert_eq!(flow.evidence.as_deref(), Some("call_expr:greet()"));
            assert_eq!(flow.confidence_class, None);
        }
    }

    /// The evidence that the route reader writes for the other forms (0884).
    #[test]
    fn inline_handler_of_each_script_route_form_is_found() {
        let conn = setup_conn();
        let (greet, _, _) = inline_symbols(&conn);
        let server = insert_file(&conn, "src/server.ts");
        insert_use(&conn, server, greet, "call_expr:greet()");
        let text = "const app = require('express')();\n\
            const f = require('fastify')();\n\
            app.route('/chain').get((q, r) => r.send(greet())).post(named);\n\
            app.all('/all', (q, r) => r.send(greet()));\n\
            f.route({ method: 'GET', url: '/object', handler: async () => greet() });\n\
            f.route({ method: 'GET', url: '/method', async handler(q, r) { greet(); } });\n\
            f.get('/options', { handler: () => greet() });\n";
        let routes = crate::index::languages::extract_routes(
            std::path::Path::new("src/server.ts"),
            text,
            &[],
        )
        .unwrap();
        for route in routes {
            conn.execute(
                "INSERT INTO api_routes
                 (method, path_pattern, handler_symbol_name, handler_file_id, framework,
                  route_source, is_dynamic, route_confidence, evidence, last_indexed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'APP_METHOD', 0, 0.5, ?6,
                         '2026-01-01T00:00:00Z')",
                rusqlite::params![
                    route.method,
                    route.path_pattern,
                    route.handler_name,
                    server,
                    route.framework,
                    route.evidence
                ],
            )
            .unwrap();
        }

        let report = greet_report(&conn, None);
        let mut found = listed(&report);
        found.sort_unstable();
        assert_eq!(found, ["/all", "/chain", "/method", "/object", "/options"]);
    }

    #[test]
    fn inline_handler_uses_the_name_as_the_file_writes_it() {
        let conn = setup_conn();
        let (greet, _, _) = inline_symbols(&conn);
        let alias = insert_file(&conn, "src/alias.ts");
        let space = insert_file(&conn, "src/space.js");
        insert_use(&conn, alias, greet, "call_expr:hi()");
        insert_use(&conn, space, greet, "method_call:u.greet(\"a\")");
        insert_inline(&conn, "/alias", alias, "(q, r) => r.send(hi())");
        insert_inline(&conn, "/not-alias", alias, "(q, r) => r.send(greet())");
        insert_inline(&conn, "/space", space, "(q, r) => r.send(u.greet(\"b\"))");
        insert_inline(&conn, "/bare", space, "(q, r) => r.send(greet())");

        assert_eq!(listed(&greet_report(&conn, None)), ["/alias", "/space"]);
    }

    /// Calls in a function of the registration file are edges, and a use can
    /// name a caller of the edited function.
    #[test]
    fn inline_handler_follows_blast_edges_from_an_edited_function() {
        let conn = setup_conn();
        let (_, _, mid) = inline_symbols(&conn);
        let setup = insert_file(&conn, "src/setup.ts");
        let top = insert_file(&conn, "src/top.ts");
        insert_use(&conn, top, mid, "call_expr:mid()");
        insert_inline(&conn, "/edge", setup, "(q, r) => r.send(greet())");
        insert_inline(&conn, "/edge-other", setup, "(q, r) => r.send(other())");
        insert_inline(&conn, "/through", top, "(q, r) => r.send(mid())");
        let edge = |from: (&str, &str), to: &str, evidence: &str| {
            blast_edge(from.0, from.1, to, "src/user.ts", "RESOLVED", evidence)
        };
        let setup_fn = ("setup", "src/setup.ts");
        let blast = BlastRadius {
            depth_applied: 1,
            edges: vec![
                edge(setup_fn, "greet", "call_expr:greet()"),
                edge(setup_fn, "other", "call_expr:other()"),
                edge(("mid", "src/user.ts"), "greet", "call_expr:greet()"),
            ],
            ..Default::default()
        };

        let report = greet_report(&conn, Some(&blast));
        assert_eq!(listed(&report), ["/edge", "/through"]);
        let direct = &report.flows[0];
        assert_eq!(direct.match_kind, MatchKind::InlineHandler);
        assert_eq!(direct.confidence_class, Some(ConfidenceClass::Resolved));
        assert_eq!(direct.evidence.as_deref(), Some("call_expr:greet()"));
        assert_eq!(report.flows[1].confidence_class, None);
    }

    #[test]
    fn inline_handler_without_the_uses_table_is_quiet_and_a_bad_one_is_unavailable() {
        let conn = setup_conn();
        inline_symbols(&conn);
        let server = insert_file(&conn, "src/server.ts");
        insert_inline(&conn, "/inline", server, "(q, r) => r.send(greet())");
        conn.execute_batch("DROP TABLE file_uses").unwrap();

        let report = greet_report(&conn, None);
        assert_eq!(report.status, AffectedFlowsStatus::Available);
        assert_eq!(report.flow_total, 0);

        conn.execute_batch("CREATE TABLE file_uses (id INTEGER PRIMARY KEY)")
            .unwrap();
        let report = greet_report(&conn, None);
        assert_eq!(report.status, AffectedFlowsStatus::Unavailable);
        assert!(report.flows.is_empty());
    }

    /// A name that the file imports and that is gone needs no edge or use.
    #[test]
    fn inline_handler_matches_a_removed_import_of_its_file() {
        let conn = setup_conn();
        let server = insert_file(&conn, "src/server.ts");
        insert_inline(&conn, "/inline", server, "(q, r) => r.send(hi())");
        insert_inline(&conn, "/space", server, "(q, r) => r.send(u.greet())");
        insert_inline(&conn, "/other", server, "(q, r) => r.send(other())");
        let mut packet = packet_of(&[change_file_only("src/user.ts")]);
        for written in ["hi", "u.greet"] {
            let import = ("src/server.ts".to_string(), written.to_string());
            packet.change_basis.removed_imports.insert(import);
        }

        let report =
            compute_packet_affected_flows(&conn, &packet, &AffectedFlowsOpts::default()).unwrap();
        assert_eq!(listed(&report), ["/inline", "/space"]);
        assert_eq!(
            report.flows[0].evidence.as_deref(),
            Some("target_removed:call_expr:hi()")
        );
    }

    #[test]
    fn route_blast_fails_on_a_fault_and_not_without_call_tables() {
        let conn = setup_conn();
        let root = tempfile::tempdir().unwrap();
        let attach = |conn: &Connection| {
            let mut packet = ImpactPacket::default();
            attach_route_blast(conn, root.path(), &Config::default(), &mut packet)
        };
        assert!(attach(&conn).is_ok());
        conn.execute_batch("ALTER TABLE project_symbols RENAME COLUMN symbol_name TO x")
            .unwrap();
        assert!(attach(&conn).is_err());
        conn.execute_batch("DROP TABLE file_uses").unwrap();
        assert!(attach(&conn).is_ok());
    }

    #[test]
    fn inline_handler_ranks_between_the_blast_kinds() {
        assert!(MatchKind::BlastSymbol < MatchKind::InlineHandler);
        assert!(MatchKind::InlineHandler < MatchKind::BlastFile);
        assert!(MatchKind::BlastSymbol.priority() < MatchKind::InlineHandler.priority());
        assert!(MatchKind::InlineHandler.priority() < MatchKind::BlastFile.priority());
        assert_eq!(MatchKind::InlineHandler.as_str(), "inline_handler");
        assert_eq!(
            serde_json::to_value(MatchKind::InlineHandler).unwrap(),
            "inline_handler"
        );
    }

    #[test]
    fn affected_flow_handler_symbol_by_id() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        let impl_f = insert_file(&conn, "src/handlers/users.rs");
        let sym = insert_symbol(&conn, impl_f, "get_users", "crate::handlers::get_users");
        insert_route(
            &conn,
            "GET",
            "/api/users",
            Some(sym),
            Some("get_users"),
            reg,
            "Axum",
            1.0,
        );
        // Unrelated route so map is non-empty even if match failed.
        let other = insert_file(&conn, "src/other.rs");
        let osym = insert_symbol(&conn, other, "health", "crate::health");
        insert_route(
            &conn,
            "GET",
            "/health",
            Some(osym),
            Some("health"),
            other,
            "Axum",
            1.0,
        );

        let changes = vec![change_with_symbol(
            "src/handlers/users.rs",
            "get_users",
            Some("crate::handlers::get_users"),
        )];
        let report =
            compute_affected_flows(&conn, &changes, None, &AffectedFlowsOpts::default()).unwrap();
        assert_eq!(report.status, AffectedFlowsStatus::Available);
        assert_eq!(report.flow_count, 1);
        assert_eq!(report.flows[0].match_kind, MatchKind::HandlerSymbol);
        assert_eq!(report.flows[0].method, "GET");
        assert_eq!(report.flows[0].path_pattern, "/api/users");
        assert!(report.flows[0].confidence_class.is_none());
    }

    #[test]
    fn affected_flow_ignores_a_handler_of_an_unchanged_file_with_the_same_name() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        let users = insert_file(&conn, "src/users.rs");
        let orders = insert_file(&conn, "src/orders.rs");
        insert_symbol(&conn, users, "list", "Api.list");
        let other = insert_symbol(&conn, orders, "list", "Api.list");
        insert_route(
            &conn,
            "GET",
            "/orders",
            Some(other),
            Some("list"),
            reg,
            "Axum",
            1.0,
        );

        let flows = |path: &str| {
            let changes = vec![change_with_symbol(path, "list", Some("Api.list"))];
            compute_affected_flows(&conn, &changes, None, &AffectedFlowsOpts::default())
                .unwrap()
                .flow_count
        };
        assert_eq!(flows("src/users.rs"), 0);
        assert_eq!(flows("src/orders.rs"), 1);
    }

    #[test]
    fn affected_flow_handler_symbol_null_id_name_impl_file() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        let impl_f = insert_file(&conn, "src/handlers/login.rs");
        let _sym = insert_symbol(&conn, impl_f, "login", "crate::handlers::login");
        // Null handler_symbol_id — name + impl file unique via project_symbols.
        insert_route(
            &conn,
            "POST",
            "/api/login",
            None,
            Some("login"),
            reg,
            "Axum",
            0.8,
        );

        let changes = vec![change_with_symbol(
            "src/handlers/login.rs",
            "login",
            Some("crate::handlers::login"),
        )];
        let report =
            compute_affected_flows(&conn, &changes, None, &AffectedFlowsOpts::default()).unwrap();
        assert_eq!(report.status, AffectedFlowsStatus::Available);
        assert_eq!(report.flow_count, 1);
        assert_eq!(report.flows[0].match_kind, MatchKind::HandlerSymbol);
        assert_eq!(report.flows[0].path_pattern, "/api/login");
    }

    #[test]
    fn affected_flow_handler_impl_file() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        let impl_f = insert_file(&conn, "src/handlers/orders.rs");
        let sym = insert_symbol(
            &conn,
            impl_f,
            "create_order",
            "crate::handlers::create_order",
        );
        insert_route(
            &conn,
            "POST",
            "/api/orders",
            Some(sym),
            Some("create_order"),
            reg,
            "Axum",
            1.0,
        );

        // File change only — no symbols resolved to handler id → impl file match.
        let changes = vec![change_file_only("src/handlers/orders.rs")];
        let report =
            compute_affected_flows(&conn, &changes, None, &AffectedFlowsOpts::default()).unwrap();
        assert_eq!(report.status, AffectedFlowsStatus::Available);
        assert_eq!(report.flow_count, 1);
        assert_eq!(report.flows[0].match_kind, MatchKind::HandlerImplFile);
        assert!(report.flows[0].confidence_class.is_none());
    }

    #[test]
    fn affected_flow_route_file_registration() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        let impl_f = insert_file(&conn, "src/handlers/ping.rs");
        let sym = insert_symbol(&conn, impl_f, "ping", "crate::handlers::ping");
        insert_route(
            &conn,
            "GET",
            "/ping",
            Some(sym),
            Some("ping"),
            reg,
            "Axum",
            1.0,
        );

        let changes = vec![change_file_only("src/router.rs")];
        let report =
            compute_affected_flows(&conn, &changes, None, &AffectedFlowsOpts::default()).unwrap();
        assert_eq!(report.status, AffectedFlowsStatus::Available);
        assert_eq!(report.flow_count, 1);
        assert_eq!(report.flows[0].match_kind, MatchKind::RouteFile);
    }

    #[test]
    fn affected_flow_blast_symbol_with_class() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        let impl_f = insert_file(&conn, "src/handlers/checkout.rs");
        let caller_f = insert_file(&conn, "src/svc/pay.rs");
        let _ = caller_f;
        let sym = insert_symbol(
            &conn,
            impl_f,
            "checkout_handler",
            "crate::handlers::checkout_handler",
        );
        insert_route(
            &conn,
            "POST",
            "/checkout",
            Some(sym),
            Some("checkout_handler"),
            reg,
            "Axum",
            1.0,
        );

        // Change an unrelated file so direct kinds miss; blast attaches the handler.
        let changes = vec![change_file_only("src/svc/pay.rs")];
        let blast = BlastRadius {
            depth_requested: 1,
            depth_applied: 1,
            edges: vec![blast_edge(
                "pay_fn",
                "src/svc/pay.rs",
                "checkout_handler",
                "src/handlers/checkout.rs",
                "RESOLVED",
                "call_expr",
            )],
            ..Default::default()
        };
        let report =
            compute_affected_flows(&conn, &changes, Some(&blast), &AffectedFlowsOpts::default())
                .unwrap();
        assert_eq!(report.status, AffectedFlowsStatus::Available);
        assert_eq!(report.flow_count, 1);
        assert_eq!(report.flows[0].match_kind, MatchKind::BlastSymbol);
        assert_eq!(
            report.flows[0].confidence_class,
            Some(ConfidenceClass::Resolved)
        );
    }

    #[test]
    fn affected_flow_blast_file_unique_handler() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        let impl_f = insert_file(&conn, "src/handlers/solo.rs");
        let sym = insert_symbol(&conn, impl_f, "solo_h", "crate::handlers::solo_h");
        insert_route(
            &conn,
            "GET",
            "/solo",
            Some(sym),
            Some("solo_h"),
            reg,
            "Axum",
            1.0,
        );

        let changes = vec![change_file_only("src/caller.rs")];
        let _ = insert_file(&conn, "src/caller.rs");
        // Edge file = impl file; symbol side is helper (not handler name) but
        // unique handler in that file → blast_file.
        let blast = BlastRadius {
            depth_requested: 1,
            depth_applied: 1,
            edges: vec![blast_edge(
                "helper",
                "src/caller.rs",
                "internal",
                "src/handlers/solo.rs",
                "RESOLVED",
                "scip:ref",
            )],
            ..Default::default()
        };
        let report =
            compute_affected_flows(&conn, &changes, Some(&blast), &AffectedFlowsOpts::default())
                .unwrap();
        assert_eq!(report.status, AffectedFlowsStatus::Available);
        assert_eq!(report.flow_count, 1);
        assert_eq!(report.flows[0].match_kind, MatchKind::BlastFile);
        assert_eq!(
            report.flows[0].confidence_class,
            Some(ConfidenceClass::ScipBound)
        );
    }

    #[test]
    fn affected_flow_available_zero_flows() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        let impl_f = insert_file(&conn, "src/handlers/x.rs");
        let sym = insert_symbol(&conn, impl_f, "x", "crate::x");
        insert_route(&conn, "GET", "/x", Some(sym), Some("x"), reg, "Axum", 1.0);

        let changes = vec![change_file_only("src/unrelated.rs")];
        let report =
            compute_affected_flows(&conn, &changes, None, &AffectedFlowsOpts::default()).unwrap();
        assert_eq!(report.status, AffectedFlowsStatus::Available);
        assert_eq!(report.flow_count, 0);
        assert_eq!(report.flow_total, 0);
        assert!(report.flows.is_empty());
        assert!(report.notes.iter().any(|n| n.contains("Registered HTTP")));
    }

    #[test]
    fn affected_flow_dedupe_doubles_keeps_best_kind() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        let impl_f = insert_file(&conn, "src/handlers/dup.rs");
        let sym = insert_symbol(&conn, impl_f, "dup_h", "crate::dup_h");
        // Two identical route rows (common re-index residue).
        insert_route(
            &conn,
            "GET",
            "/dup",
            Some(sym),
            Some("dup_h"),
            reg,
            "Axum",
            0.5,
        );
        insert_route(
            &conn,
            "GET",
            "/dup",
            Some(sym),
            Some("dup_h"),
            reg,
            "Axum",
            0.9,
        );

        let changes = vec![change_with_symbol(
            "src/handlers/dup.rs",
            "dup_h",
            Some("crate::dup_h"),
        )];
        let report =
            compute_affected_flows(&conn, &changes, None, &AffectedFlowsOpts::default()).unwrap();
        assert_eq!(report.status, AffectedFlowsStatus::Available);
        assert_eq!(report.flow_count, 1);
        assert_eq!(report.flows[0].match_kind, MatchKind::HandlerSymbol);
        // Higher route_confidence preferred on kind tie (both handler_symbol).
        assert_eq!(report.flows[0].route_confidence, Some(0.9));
    }

    #[test]
    fn affected_flow_blast_absent_still_runs_direct() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        let impl_f = insert_file(&conn, "src/handlers/y.rs");
        let sym = insert_symbol(&conn, impl_f, "y_h", "crate::y_h");
        insert_route(&conn, "GET", "/y", Some(sym), Some("y_h"), reg, "Axum", 1.0);

        let changes = vec![change_file_only("src/router.rs")];
        let report =
            compute_affected_flows(&conn, &changes, None, &AffectedFlowsOpts::default()).unwrap();
        assert_eq!(report.flow_count, 1);
        assert_eq!(report.flows[0].match_kind, MatchKind::RouteFile);
        assert!(report.flows[0].confidence_class.is_none());
    }

    #[test]
    fn affected_flow_class_only_on_blast_path() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        let impl_f = insert_file(&conn, "src/handlers/z.rs");
        let sym = insert_symbol(&conn, impl_f, "z_h", "crate::z_h");
        insert_route(&conn, "GET", "/z", Some(sym), Some("z_h"), reg, "Axum", 1.0);

        // Direct match must omit confidenceClass even if blast also would match.
        let changes = vec![change_with_symbol(
            "src/handlers/z.rs",
            "z_h",
            Some("crate::z_h"),
        )];
        let blast = BlastRadius {
            depth_requested: 1,
            depth_applied: 1,
            edges: vec![blast_edge(
                "z_h",
                "src/handlers/z.rs",
                "dep",
                "src/dep.rs",
                "RESOLVED",
                "scip:ref",
            )],
            ..Default::default()
        };
        let report =
            compute_affected_flows(&conn, &changes, Some(&blast), &AffectedFlowsOpts::default())
                .unwrap();
        assert_eq!(report.flows[0].match_kind, MatchKind::HandlerSymbol);
        assert!(
            report.flows[0].confidence_class.is_none(),
            "direct matches must not stamp confidenceClass"
        );
    }

    #[test]
    fn affected_flow_bare_name_fp_rejection() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        let impl_f = insert_file(&conn, "src/handlers/real.rs");
        let unrelated = insert_file(&conn, "src/other/unrelated.rs");
        let _ = unrelated;
        let sym = insert_symbol(&conn, impl_f, "handle", "crate::handlers::handle");
        insert_route(
            &conn,
            "GET",
            "/real",
            Some(sym),
            Some("handle"),
            reg,
            "Axum",
            1.0,
        );

        // Change unrelated file; blast edge uses common name "handle" on a different file.
        let changes = vec![change_file_only("src/other/unrelated.rs")];
        let blast = BlastRadius {
            depth_requested: 1,
            depth_applied: 1,
            edges: vec![blast_edge(
                "handle",
                "src/other/unrelated.rs",
                "new",
                "src/other/elsewhere.rs",
                "RESOLVED",
                "call_expr",
            )],
            ..Default::default()
        };
        let report =
            compute_affected_flows(&conn, &changes, Some(&blast), &AffectedFlowsOpts::default())
                .unwrap();
        assert_eq!(report.status, AffectedFlowsStatus::Available);
        assert_eq!(
            report.flow_count, 0,
            "common symbol name on unrelated edge file must NOT attach handler: {:?}",
            report.flows
        );
    }

    #[test]
    fn affected_flow_missing_table_status() {
        let conn = bare_conn();
        let report = compute_affected_flows(
            &conn,
            &[change_file_only("src/x.rs")],
            None,
            &AffectedFlowsOpts::default(),
        )
        .unwrap();
        assert_eq!(report.status, AffectedFlowsStatus::MissingTable);
    }

    #[test]
    fn affected_flow_empty_map_status() {
        let conn = setup_conn();
        let report = compute_affected_flows(
            &conn,
            &[change_file_only("src/x.rs")],
            None,
            &AffectedFlowsOpts::default(),
        )
        .unwrap();
        assert_eq!(report.status, AffectedFlowsStatus::EmptyMap);
        assert_ne!(report.status, AffectedFlowsStatus::MissingTable);
    }

    #[test]
    fn affected_flow_no_change_seeds_status() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        let impl_f = insert_file(&conn, "src/h.rs");
        let sym = insert_symbol(&conn, impl_f, "h", "crate::h");
        insert_route(&conn, "GET", "/h", Some(sym), Some("h"), reg, "Axum", 1.0);

        let report =
            compute_affected_flows(&conn, &[], None, &AffectedFlowsOpts::default()).unwrap();
        assert_eq!(report.status, AffectedFlowsStatus::NoChangeSeeds);
    }

    #[test]
    fn affected_flow_unavailable_without_conn() {
        let report = compute_pr_affected_flows_soft(
            None,
            &[change_file_only("src/x.rs")],
            None,
            &AffectedFlowsOpts::default(),
        );
        assert_eq!(report.status, AffectedFlowsStatus::Unavailable);
        assert!(report.notes.iter().any(|n| n.contains("Registered HTTP")));
    }

    #[test]
    fn affected_flow_caps_at_20() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        for i in 0..25 {
            let f = insert_file(&conn, &format!("src/h{i:02}.rs"));
            let s = insert_symbol(&conn, f, &format!("h{i:02}"), &format!("crate::h{i:02}"));
            insert_route(
                &conn,
                "GET",
                &format!("/p{i:02}"),
                Some(s),
                Some(&format!("h{i:02}")),
                reg,
                "Axum",
                1.0,
            );
        }
        let changes = vec![change_file_only("src/router.rs")];
        let report =
            compute_affected_flows(&conn, &changes, None, &AffectedFlowsOpts::default()).unwrap();
        assert!(report.flow_capped);
        assert_eq!(report.flows.len(), FLOWS_CAP);
        assert_eq!(report.flow_total, 25);
        assert_eq!(report.flow_count, FLOWS_CAP);
    }

    /// 0776: the cut keeps the routes whose handler was edited or removed, then
    /// a caller of an edited function. The whole file is changed, so all 25 match.
    #[test]
    fn a_list_cut_at_the_cap_keeps_the_edited_routes() {
        let paths = capped_paths(None);
        assert_eq!(paths[..5], ["/p24", "/p22", "/p23", "/p00", "/p01"]);
    }

    /// The index still knows the renamed file by its old path.
    #[test]
    fn a_list_cut_at_the_cap_keeps_the_edited_routes_of_a_renamed_file() {
        let paths = capped_paths(Some("src/renamed.rs"));
        assert_eq!(paths[..4], ["/p24", "/p23", "/p00", "/p01"]);
    }

    /// 25 routes of `src/router.rs`: `h24` edited, `h23` calls it, and `h22`
    /// removed unless the file is renamed.
    fn capped_paths(renamed_to: Option<&str>) -> Vec<String> {
        use crate::impact::packet::{FileBasis, PreviousContent, SymbolComparison, symbol_id};
        use std::collections::BTreeMap;

        let conn = setup_conn();
        let file = insert_file(&conn, "src/router.rs");
        let mut symbols = Vec::new();
        let mut removed_callables = Vec::new();
        let mut symbol_changes = BTreeMap::new();
        for i in 0..25 {
            let name = format!("h{i:02}");
            let id = insert_symbol(&conn, file, &name, &format!("crate::{name}"));
            insert_route(
                &conn,
                "GET",
                &format!("/p{i:02}"),
                Some(id),
                Some(&name),
                file,
                "Axum",
                1.0,
            );
            let symbol = Symbol {
                name,
                kind: SymbolKind::Function,
                is_public: false,
                cognitive_complexity: None,
                cyclomatic_complexity: None,
                line_start: None,
                line_end: None,
                qualified_name: Some(format!("crate::h{i:02}")),
                byte_start: None,
                byte_end: None,
                entrypoint_kind: None,
                metadata: BTreeMap::new(),
            };
            if i == 22 && renamed_to.is_none() {
                removed_callables.push(symbol);
                continue;
            }
            let change = if i == 24 {
                SymbolChange::Modified
            } else {
                SymbolChange::Unchanged
            };
            symbol_changes.insert(symbol_id(&symbol), change);
            symbols.push(symbol);
        }
        let mut changed = change_file_only(renamed_to.unwrap_or("src/router.rs"));
        if renamed_to.is_some() {
            changed.status = "Renamed".to_string();
            changed.old_path = Some(PathBuf::from("src/router.rs"));
        }
        changed.symbols = Some(symbols);
        let mut packet = ImpactPacket {
            blast_radius: Some(BlastRadius {
                edges: vec![BlastEdge {
                    hop: 1,
                    direction: "caller".into(),
                    from_symbol: "h23".into(),
                    from_file: "src/router.rs".into(),
                    to_symbol: "h24".into(),
                    to_file: "src/router.rs".into(),
                    resolution_status: String::new(),
                    evidence: String::new(),
                    confidence: None,
                    expandable: false,
                    confidence_class: Default::default(),
                    callee_id: None,
                    from_line: None,
                    to_edited: false,
                }],
                ..Default::default()
            }),
            ..ImpactPacket::default()
        };
        packet.change_basis.files = Some(BTreeMap::from([(
            changed.path.clone(),
            FileBasis {
                previous: PreviousContent::Unknown,
                other_on_disk: false,
                previous_symbols: None,
                comparison: SymbolComparison {
                    symbol_changes,
                    removed_callables,
                    ..Default::default()
                },
            },
        )]));
        packet.changes = vec![changed];

        let opts = AffectedFlowsOpts::default();
        let report = compute_packet_affected_flows(&conn, &packet, &opts).unwrap();
        assert_eq!((report.flows.len(), report.flow_total), (FLOWS_CAP, 25));
        assert!(report.flow_capped);
        report
            .flows
            .into_iter()
            .map(|flow| flow.path_pattern)
            .collect()
    }

    /// Unavailable (probe/load fault) must Err for filter consumers — not
    /// silent empty that would claim "no endpoints changed".
    #[test]
    fn match_affected_route_keys_unavailable_returns_err() {
        // Minimal table so probe sees non-empty map, but load_routes SELECT
        // fails (wrong schema) → Unavailable Early → Err for filter callers.
        let conn = bare_conn();
        conn.execute_batch(
            "CREATE TABLE api_routes (id INTEGER PRIMARY KEY);
             INSERT INTO api_routes (id) VALUES (1);",
        )
        .expect("stub api_routes");

        let err = match_affected_route_keys(
            &conn,
            &packet_of(&[change_file_only("src/h.rs")]),
            &AffectedFlowsOpts::default(),
        )
        .expect_err("unavailable must not become Ok(empty)");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("failed to match affected routes")
                || msg.contains("unavailable")
                || msg.contains("load failed"),
            "expected failure context, got: {msg}"
        );
    }

    /// Honest empty statuses stay Ok(empty) — not Err.
    #[test]
    fn match_affected_route_keys_empty_map_is_ok_empty() {
        let conn = setup_conn();
        let keys = match_affected_route_keys(
            &conn,
            &packet_of(&[change_file_only("src/x.rs")]),
            &AffectedFlowsOpts::default(),
        )
        .expect("empty_map is honest empty, not Err");
        assert!(keys.is_empty());
    }

    /// Filter consumers (`endpoints --changed`) must see every matched route key
    /// even when the report payload is capped at FLOWS_CAP.
    #[test]
    fn match_affected_route_keys_uncapped_beyond_flows_cap() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        for i in 0..25 {
            let f = insert_file(&conn, &format!("src/h{i:02}.rs"));
            let s = insert_symbol(&conn, f, &format!("h{i:02}"), &format!("crate::h{i:02}"));
            insert_route(
                &conn,
                "GET",
                &format!("/p{i:02}"),
                Some(s),
                Some(&format!("h{i:02}")),
                reg,
                "Axum",
                1.0,
            );
        }
        let changes = vec![change_file_only("src/router.rs")];
        let keys =
            match_affected_route_keys(&conn, &packet_of(&changes), &AffectedFlowsOpts::default())
                .unwrap();
        assert_eq!(
            keys.len(),
            25,
            "filter keys must not inherit FLOWS_CAP truncate"
        );
        for i in 0..25 {
            assert!(
                keys.contains(&(
                    "GET".to_string(),
                    format!("/p{i:02}"),
                    "Axum".to_string(),
                    Some("src/router.rs".to_string()),
                )),
                "missing key for /p{i:02}: {:?}",
                keys
            );
        }
        // Report path still caps for payload consumers.
        let report =
            compute_affected_flows(&conn, &changes, None, &AffectedFlowsOpts::default()).unwrap();
        assert_eq!(report.flows.len(), FLOWS_CAP);
        assert_eq!(report.flow_total, 25);
        assert!(report.flow_capped);
    }

    #[test]
    fn affected_flow_keeps_the_route_of_each_registration_file() {
        let conn = setup_conn();
        for file in [
            "api/src/index.ts",
            "api/dist/index.js",
            "worker/src/index.ts",
            "worker/dist/index.js",
        ] {
            let id = insert_file(&conn, file);
            insert_route(&conn, "GET", "/health", None, None, id, "express", 1.0);
        }
        let report = |changed: &[&str]| {
            let changes: Vec<ChangedFile> =
                changed.iter().map(|file| change_file_only(file)).collect();
            compute_affected_flows(&conn, &changes, None, &AffectedFlowsOpts::default()).unwrap()
        };
        let files = |report: &AffectedFlowsReport| -> Vec<String> {
            report
                .flows
                .iter()
                .filter_map(|flow| flow.handler_file.clone())
                .collect()
        };

        let both = report(&[
            "api/src/index.ts",
            "api/dist/index.js",
            "worker/src/index.ts",
            "worker/dist/index.js",
        ]);
        assert_eq!(both.flow_total, 2);
        assert_eq!(files(&both), ["api/src/index.ts", "worker/src/index.ts"]);
        // Only the script of one service: its route alone, shown by the script.
        let built = report(&["worker/dist/index.js"]);
        assert_eq!(files(&built), ["worker/dist/index.js"]);
    }

    #[test]
    fn affected_flow_sort_order_deterministic() {
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        let fa = insert_file(&conn, "src/a.rs");
        let fb = insert_file(&conn, "src/b.rs");
        let sa = insert_symbol(&conn, fa, "a_h", "crate::a_h");
        let sb = insert_symbol(&conn, fb, "b_h", "crate::b_h");
        insert_route(&conn, "POST", "/b", Some(sb), Some("b_h"), reg, "Axum", 1.0);
        insert_route(&conn, "GET", "/a", Some(sa), Some("a_h"), reg, "Axum", 1.0);

        let changes = vec![change_file_only("src/router.rs")];
        let r1 =
            compute_affected_flows(&conn, &changes, None, &AffectedFlowsOpts::default()).unwrap();
        let r2 =
            compute_affected_flows(&conn, &changes, None, &AffectedFlowsOpts::default()).unwrap();
        let j1 = serde_json::to_string(&r1).unwrap();
        let j2 = serde_json::to_string(&r2).unwrap();
        assert_eq!(j1, j2);
        assert_eq!(r1.flows[0].path_pattern, "/a");
        assert_eq!(r1.flows[1].path_pattern, "/b");
        assert!(j1.contains("\"status\":\"available\""));
        assert!(j1.contains("flowCount"));
        assert!(j1.contains("matchKind"));
    }

    #[test]
    fn affected_flow_handler_symbol_not_via_registration_file() {
        // Null-id name match must use impl file via project_symbols, not router.rs.
        let conn = setup_conn();
        let reg = insert_file(&conn, "src/router.rs");
        // Symbol lives in impl file; name is common.
        let impl_f = insert_file(&conn, "src/handlers/common.rs");
        let _ = insert_symbol(&conn, impl_f, "index", "crate::handlers::index");
        insert_route(&conn, "GET", "/", None, Some("index"), reg, "Axum", 1.0);

        // Changing only the registration file with a same-named symbol entry must
        // not produce handler_symbol via registration site (route_file is OK).
        let changes = vec![change_with_symbol("src/router.rs", "index", None)];
        // No project_symbols row for index@router.rs → not handler_symbol.
        let report =
            compute_affected_flows(&conn, &changes, None, &AffectedFlowsOpts::default()).unwrap();
        assert_eq!(report.flow_count, 1);
        assert_eq!(
            report.flows[0].match_kind,
            MatchKind::RouteFile,
            "null-id name must not bind via registration file: {:?}",
            report.flows[0]
        );
    }

    #[test]
    fn affected_flow_json_snake_status_camel_fields() {
        let report = AffectedFlowsReport::unavailable();
        let j = serde_json::to_value(&report).unwrap();
        assert_eq!(j["status"], "unavailable");
        assert!(j.get("flowCount").is_some());
        assert!(j.get("flow_count").is_none());
        assert!(j.get("matchKind").is_none()); // no flows
    }
}
