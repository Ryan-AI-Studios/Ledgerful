//! Build change-context packets (in-memory impact; no latest-impact rewrite).

use super::packet::*;
use super::storage::{open_storage_for_change_context, storage_unavailable_reason};
use crate::config::model::Config;
use crate::git::RepoSnapshot;
use crate::git::repo::{get_head_info, merge_base_with_head, open_repo};
use crate::impact::analysis::gone_imports::{GONE_IMPORT_KIND, GONE_NAME_KIND};
use crate::impact::budget::is_overall_stop;
use crate::impact::enrichment::blast::{JAVA_CALLERS_UNKNOWN_NOTE, SeedLookup};
use crate::impact::enrichment::change_hints::LinkCount;
use crate::impact::enrichment::coupling::{INCOMPLETE_CALL_GRAPH_NOTE, NO_CALL_GRAPH_NOTE};
use crate::impact::enrichment::edge_confidence::ConfidenceClass;
use crate::impact::packet::{ImpactPacket, RiskLevel, RiskReason, SymbolChange, primary_changes};
use crate::index::symbols::{Symbol, SymbolKind};
use crate::state::damaged_database::Look;
use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use chrono::{DateTime, Duration, Utc};
use miette::Result;
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

/// The next action when there is nothing to do.
const NO_WORK: &str = "no structural work required";

/// Build a change-context packet for the current layout/storage/config.
///
/// Impact is always computed in-memory (no `latest-impact.json` rewrite).
/// Doctor and ledger always report **present** workspace state even when
/// `--base-ref` time-travels structural impact.
pub fn build_change_context(
    opts: &ChangeContextOpts,
    layout: &Layout,
    storage: &StorageManager,
    config: &Config,
) -> Result<ChangeContextPacket> {
    // Usage error: hard-fail (do not fold into not_ready).
    if !opts.paths.is_empty() && opts.base_ref.is_some() {
        return Err(miette::miette!(
            "--paths and --base-ref are mutually exclusive"
        ));
    }

    let project_root = layout.root.as_std_path();
    let mut config = config.clone();
    let mut analysis_warnings: Vec<String> = Vec::new();

    if let Some(note) = crate::impact::enrichment::blast::apply_cli_blast_depth(
        &mut config.impact.blast_depth,
        config.impact.blast_depth_max,
        opts.blast_depth,
    ) {
        analysis_warnings.push(note);
    }

    // Also a usage error: a path outside the repository gets no risk answer.
    let prospective = if opts.paths.is_empty() {
        Vec::new()
    } else {
        crate::commands::impact::parse_prospective_paths(project_root, &opts.paths)?
    };

    let impact = match compute_structural_impact(opts, prospective, storage, &config, project_root)
    {
        Ok(packet) => packet,
        Err(e) => {
            let (ledger, ledger_warnings) =
                read_ledger_section_with_warnings(layout, storage, &config);
            let mut packet = not_ready_packet(
                format!("impact computation failed: {e}"),
                opts.base_ref.clone(),
                read_doctor_section(layout),
                ledger,
                NotReadyErrorClass::Other,
            );
            packet.analysis_warnings.extend(ledger_warnings);
            advise_on_damage(&mut packet, &e, layout);
            return Ok(packet);
        }
    };

    analysis_warnings.extend(impact.analysis_warnings.iter().cloned());

    let mut doctor = read_doctor_section(layout);
    let (ledger, ledger_warnings) = read_ledger_section_with_warnings(layout, storage, &config);
    let damage_advice = crate::state::damaged_database::ledger_table_advice(
        storage.get_connection(),
        layout.state_subdir().as_std_path(),
        if ledger.pending_count.is_none() {
            Look::Whole
        } else {
            Look::FirstRow
        },
    );
    if damage_advice.is_some() || ledger.pending_count.is_none() {
        doctor.distrust();
    }

    let path_mode =
        crate::impact::path_class::path_mode_from_include_governance(opts.include_governance);
    let ReadSet {
        entries: read_set,
        capped: read_set_capped,
        total: read_set_total_candidates,
        changed_left_out,
        dependents_left_out,
    } = build_read_set(
        &impact,
        opts.max_files,
        config.temporal.coupling_threshold,
        path_mode,
    );

    let cap_note = read_set_capped.then(|| {
        format!(
            "readSet capped at {} of {} candidates; {changed_left_out} changed files and {dependents_left_out} dependents left out; use `ledgerful scan --impact --json` for full set",
            opts.max_files, read_set_total_candidates
        )
    });

    let has_file_changes = !impact.changes.is_empty();
    // A clean tree says nothing when the open transactions are unknown (0871).
    if !has_file_changes && ledger.pending_count.is_none() {
        let mut packet = not_ready_packet(
            "the open transactions could not be read".to_string(),
            opts.base_ref.clone(),
            doctor,
            ledger,
            NotReadyErrorClass::Other,
        );
        analysis_warnings.extend(ledger_warnings);
        analysis_warnings.sort();
        analysis_warnings.dedup();
        packet.analysis_warnings = analysis_warnings;
        if let Some(advice) = damage_advice {
            packet.next_actions = vec![advice];
        }
        return Ok(packet);
    }
    let status = if !has_file_changes && ledger.pending_count == Some(0) {
        "empty"
    } else {
        "ready"
    };

    let change_hints = if has_file_changes {
        Some(compute_change_hints_for_impact(
            &impact,
            project_root,
            storage.get_connection(),
        ))
    } else {
        None
    };

    let summary = compose_summary(
        status,
        has_file_changes,
        &impact,
        &ledger,
        &doctor,
        change_hints.as_ref(),
    );
    let agent_summary = Some(build_agent_summary(
        &impact,
        change_hints.as_ref(),
        risk_level_str(impact.risk_level),
    ));
    let risk_reasons =
        select_risk_reasons(&impact.risk_reasons, &impact.reason_grades, opts.detail);
    let mut warnings = trim_reasons(&analysis_warnings, opts.detail);
    // Never trimmed away: without it a low risk level reads as complete.
    let derived_note = crate::index::derived_rows::risk_note(storage.get_connection());
    warnings.extend(derived_note.clone());
    warnings.extend(impact.change_basis.call_graph_warning());
    // Nor this one: it says that changed files are missing from the list.
    warnings.extend(cap_note);
    warnings.extend(ledger_warnings);
    warnings.sort();
    warnings.dedup();

    let mut next_actions = compose_next_actions(
        status,
        &doctor,
        &ledger,
        read_set_capped,
        has_file_changes,
        call_graph_missing(&impact),
        change_hints.as_ref(),
    );
    if call_graph_incomplete(&impact)
        || crate::index::test_links::are_missing(storage.get_connection())
        || derived_note.is_some()
    {
        next_actions.push("ledgerful index --incremental".to_string());
        next_actions.sort();
        next_actions.dedup();
    }
    if let Some(advice) = damage_advice {
        next_actions.retain(|action| action != NO_WORK);
        next_actions.push(advice);
        next_actions.sort();
    }

    let blast = impact.blast_radius.as_ref().map(|b| BlastSummary {
        depth: b.depth_applied,
        must_touch_file_count: b.must_touch_files.len(),
        must_touch_symbol_count: b.must_touch_symbols.len(),
        confidence_summary: b.confidence_summary,
        honesty_notes: b.honesty_notes.clone(),
    });

    let test_coverage = Some(summarize_test_coverage(storage, &impact));
    let affected_flows = Some(summarize_affected_flows(storage, &impact, opts.detail));

    Ok(ChangeContextPacket {
        schema_version: CHANGE_CONTEXT_SCHEMA_VERSION,
        status: status.to_string(),
        summary,
        agent_summary,
        reason: None,
        head_hash: impact.head_hash.clone(),
        base_ref: opts.base_ref.clone(),
        risk_level: Some(risk_level_str(impact.risk_level).to_string()),
        risk_reasons: risk_reasons.chosen,
        risk_reasons_omitted: risk_reasons.omitted,
        read_set,
        read_set_capped,
        read_set_total_candidates,
        blast,
        test_coverage,
        affected_flows,
        change_hints,
        doctor,
        ledger,
        analysis_warnings: warnings,
        // 0124 RO uses `not_ready_packet` (empty `freshness[]`), not
        // `permission_denied: true` on this path.
        freshness: if impact.completeness.as_ref().is_some_and(is_overall_stop) {
            Vec::new()
        } else {
            let mut rows = classify_change_context_freshness(layout, storage, &config, false);
            let calls = impact.change_basis.call_graph.as_ref();
            rows.extend(calls.map(|graph| graph.row()));
            rows
        },
        next_actions,
        impact_schema_version: Some(impact.schema_version.clone()),
        completeness: impact.completeness.clone(),
        scope_note: impact.scope_note.clone(),
    })
}

pub(crate) fn compute_structural_impact(
    opts: &ChangeContextOpts,
    prospective: Vec<String>,
    storage: &StorageManager,
    config: &Config,
    project_root: &Path,
) -> Result<ImpactPacket> {
    if !opts.paths.is_empty() && opts.base_ref.is_some() {
        return Err(miette::miette!(
            "--paths and --base-ref are mutually exclusive"
        ));
    }

    if !prospective.is_empty() {
        let snapshot =
            crate::commands::impact::build_prospective_snapshot(project_root, &prospective)?;
        return crate::commands::impact::compute_impact_from_snapshot_in_memory_with_history(
            storage,
            config,
            project_root,
            snapshot,
            opts.include_governance,
            "prospective",
            prospective,
            history_opts_from(opts, config, "prospective"),
        );
    }

    if let Some(ref base_ref) = opts.base_ref {
        let snapshot = build_repo_snapshot_from_base_ref(project_root, base_ref, config)?;
        let mut history_opts = history_opts_from(opts, config, "base_ref");
        history_opts.base_commit = merge_base_with_head(&open_repo(project_root)?, base_ref);
        return crate::commands::impact::compute_impact_from_snapshot_in_memory_with_history(
            storage,
            config,
            project_root,
            snapshot,
            opts.include_governance,
            "base_ref",
            Vec::new(),
            history_opts,
        );
    }

    // Working tree — always with_mode so pathMode is set before temporal demotion.
    let repo = open_repo(project_root)?;
    let (head_hash, branch_name) = get_head_info(&repo)?;
    let all_changes = crate::git::status::get_repo_status(&repo)?;
    let changes = crate::git::ignore::filter_ignored_changes(
        all_changes,
        &config.watch.ignore_patterns,
        true,
    )?;
    let is_clean = changes.is_empty();
    let snapshot = RepoSnapshot {
        head_hash,
        branch_name,
        is_clean,
        changes,
    };
    crate::commands::impact::compute_impact_from_snapshot_in_memory_with_history(
        storage,
        config,
        project_root,
        snapshot,
        opts.include_governance,
        "working_tree",
        Vec::new(),
        history_opts_from(opts, config, "working_tree"),
    )
}

fn history_opts_from(
    opts: &ChangeContextOpts,
    config: &Config,
    analysis_mode: &str,
) -> crate::impact::orchestrator::ImpactHistoryOpts {
    crate::impact::orchestrator::ImpactHistoryOpts::for_run(
        opts.skip_git_history_enrichment,
        std::sync::Arc::clone(&opts.cancel),
        analysis_mode,
        opts.timeout,
        config,
    )
}

/// Build a [`RepoSnapshot`] from `git diff base_ref...HEAD` (structure only).
pub(crate) fn build_repo_snapshot_from_base_ref(
    project_root: &Path,
    base_ref: &str,
    config: &Config,
) -> Result<RepoSnapshot> {
    let repo = open_repo(project_root)?;
    let (head_hash, branch_name) = get_head_info(&repo)?;
    let all_changes = crate::commands::scan::files_changed_since(project_root, base_ref)?;
    let changes = crate::git::ignore::filter_ignored_changes(
        all_changes,
        &config.watch.ignore_patterns,
        true,
    )?;
    let is_clean = changes.is_empty();
    Ok(RepoSnapshot {
        head_hash,
        branch_name,
        is_clean,
        changes,
    })
}

pub(crate) fn not_ready_packet(
    reason: String,
    base_ref: Option<String>,
    doctor: DoctorSection,
    ledger: LedgerSection,
    class: NotReadyErrorClass,
) -> ChangeContextPacket {
    let mut doctor = doctor;
    if ledger.pending_count.is_none() {
        doctor.distrust();
    }
    ChangeContextPacket {
        schema_version: CHANGE_CONTEXT_SCHEMA_VERSION,
        status: "not_ready".to_string(),
        summary: format!("Change context not ready: {reason}"),
        agent_summary: None,
        reason: Some(reason),
        head_hash: None,
        base_ref,
        risk_level: None,
        risk_reasons: Vec::new(),
        risk_reasons_omitted: None,
        read_set: Vec::new(),
        read_set_capped: false,
        read_set_total_candidates: 0,
        blast: None,
        test_coverage: None,
        affected_flows: None,
        change_hints: None,
        doctor,
        ledger,
        analysis_warnings: Vec::new(),
        freshness: Vec::new(),
        next_actions: next_actions_for_class(class),
        impact_schema_version: None,
        completeness: None,
        scope_note: None,
    }
}

/// A damaged database or graph store has its own advice (0851). `init` and
/// `index --incremental` fail on it.
pub(crate) fn advise_on_damage(
    packet: &mut ChangeContextPacket,
    error: &miette::Report,
    layout: &Layout,
) {
    let state = layout.state_subdir();
    if let Some(help) =
        crate::state::damaged_database::damaged_database_help_in(error, state.as_std_path())
    {
        packet.next_actions = vec![help];
    }
}

/// Classify derived + impact rows. `permission_denied` omits Class C
/// `refresh` strings. Production PermissionDenied short-circuits to
/// [`not_ready_packet`] (empty array); pass `false` from
/// [`build_change_context`].
pub(crate) fn classify_change_context_freshness(
    layout: &Layout,
    storage: &StorageManager,
    config: &Config,
    permission_denied: bool,
) -> Vec<crate::index::surface_freshness::SurfaceFreshness> {
    use crate::index::surface_freshness::{
        ClassifySurfaceFreshness, classify_surface_freshness, embeddings_probe_from_storage,
        impact_freshness_row, probe_named_table, read_indexed_head,
    };

    let conn = storage.get_connection();
    let compared_head = crate::git::repo::open_repo(layout.root.as_std_path())
        .ok()
        .and_then(|repo| get_head_info(&repo).ok())
        .and_then(|(hash, _)| hash);
    let indexed_head = read_indexed_head(conn);
    let configured = crate::embed::client::is_embedding_backend_configured(&config.local_model);
    let mut rows = classify_surface_freshness(ClassifySurfaceFreshness {
        files_stale: None,
        compared_head: compared_head.as_deref(),
        indexed_head: indexed_head.as_deref(),
        mapping: probe_named_table(conn, "test_mapping"),
        routes: probe_named_table(conn, "api_routes"),
        embeddings: embeddings_probe_from_storage(configured, storage, layout.root.as_std_path()),
        derived: crate::index::derived_rows::missing_names(conn),
        permission_denied,
    });
    if let Some(impact) =
        crate::state::reports::check_live_impact_freshness(layout, &config.watch.ignore_patterns)
    {
        rows.push(impact_freshness_row(&impact, permission_denied));
    }
    rows
}

const TOP_SYMBOLS: usize = 5;

/// Changed symbols: innermost first, then public before private, then by path
/// and position, then removed names. Other names only when nothing is known to
/// have changed (0720).
fn top_symbols(impact: &ImpactPacket) -> Vec<String> {
    symbol_names(impact, false)
}

/// `affectedSymbols` of `review`: like `top_symbols`, but the names whose change
/// is unknown always follow, so that a file that was not compared stays visible.
pub(crate) fn affected_symbols(impact: &ImpactPacket) -> Vec<String> {
    symbol_names(impact, true)
}

fn symbol_names(impact: &ImpactPacket, keep_unknown: bool) -> Vec<String> {
    let mut changed = Vec::new();
    let mut removed = Vec::new();
    let mut unknown: Vec<String> = Vec::new();
    for c in primary_changes(&impact.changes) {
        if let Some(comparison) = impact.symbol_comparison(c)
            && comparison.removal_proven
        {
            for s in &comparison.missing {
                let name = s.qualified_name.as_ref().unwrap_or(&s.name);
                removed.push((c.path.as_path(), s.byte_start, name.clone()));
            }
        }
        let Some(ref syms) = c.symbols else {
            continue;
        };
        let mut edited = Vec::new();
        for s in syms {
            let name = s.qualified_name.as_ref().unwrap_or(&s.name);
            if name.is_empty() {
                continue;
            }
            match impact.symbol_change(c, s) {
                Some(SymbolChange::Unchanged) => {}
                Some(_) => edited.push((s, name)),
                None => unknown.push(name.clone()),
            }
        }
        for &(s, name) in &edited {
            let encloses = edited.iter().any(|&(inner, _)| encloses(s, inner));
            changed.push((
                encloses,
                !s.is_public,
                c.path.as_path(),
                s.byte_start,
                name.clone(),
            ));
        }
    }

    changed.sort();
    removed.sort();
    unknown.sort();
    if !keep_unknown && !(changed.is_empty() && removed.is_empty()) {
        unknown.clear();
    }
    let mut names: Vec<String> = changed
        .into_iter()
        .map(|entry| entry.4)
        .chain(removed.into_iter().map(|entry| entry.2))
        .chain(unknown)
        .collect();
    let mut seen = BTreeSet::new();
    names.retain(|name| seen.insert(name.clone()));
    names.truncate(TOP_SYMBOLS);
    names
}

fn encloses(outer: &Symbol, inner: &Symbol) -> bool {
    match (
        outer.byte_start,
        outer.byte_end,
        inner.byte_start,
        inner.byte_end,
    ) {
        (Some(a), Some(b), Some(c), Some(d)) => a <= c && d <= b && (a, b) != (c, d),
        _ => false,
    }
}

/// Build structured agentSummary from impact + optional changeHints (0173).
pub(crate) fn build_agent_summary(
    impact: &ImpactPacket,
    change_hints: Option<&crate::impact::enrichment::change_hints::ChangeHintsReport>,
    risk: &str,
) -> AgentSummary {
    use crate::impact::path_class::{PathClass, classify_path_buf};

    let mut counts = ChangedClassCounts::default();
    for c in &impact.changes {
        counts.total += 1;
        match classify_path_buf(&c.path) {
            PathClass::Code => counts.code += 1,
            PathClass::Governance => counts.governance += 1,
            PathClass::Contract => counts.contract += 1,
        }
    }

    let top_symbols = top_symbols(impact);

    let mut must_touch_sample = gone_importers(impact);
    if let Some(blast) = &impact.blast_radius {
        for path in blast.read_order() {
            if !must_touch_sample.contains(&path) {
                must_touch_sample.push(path);
            }
        }
    }
    must_touch_sample.truncate(5);

    let mut suggested_tests_sample: Vec<String> = Vec::new();
    if let Some(hints) = change_hints {
        for t in &hints.suggested_tests {
            suggested_tests_sample.push(t.path.replace('\\', "/"));
        }
    }
    // The paths are unique and in the order of `suggestedTests`.
    suggested_tests_sample.truncate(3);

    let demoted = impact.demoted_temporal_count;
    let risk_one_liner = risk_one_liner(impact, risk);

    AgentSummary {
        risk_one_liner,
        changed: counts,
        top_symbols,
        must_touch_sample,
        suggested_tests_sample,
        demoted_temporal_count: demoted,
        path_mode: impact.path_mode.clone(),
        analysis_mode: impact.analysis_mode.clone(),
    }
}

/// The level, the strongest reason in plain words and how many others there
/// are: `high: signature of parse changed, load still calls it (+2 more)`.
fn risk_one_liner(impact: &ImpactPacket, risk: &str) -> String {
    let strongest = impact
        .risk_reasons
        .iter()
        .map(|reason| impact.reason_level(reason))
        .max();
    // Of the strongest ones, one that names its cause in plain words, then as
    // the list of reasons ranks them.
    let lead = impact
        .risk_reasons
        .iter()
        .filter(|reason| Some(impact.reason_level(reason)) == strongest)
        .min_by_key(|reason| {
            let kind = reason_kind(reason);
            let plain = impact
                .reason_grades
                .get(reason.as_str())
                .and_then(|grade| grade.plain.as_deref());
            // It names only a file; an edited function says more.
            let vague = matches!(
                kind,
                "Code outside known symbols changed" | "Private code changed"
            );
            (
                // A file that no longer loads goes first (0820, 0821).
                kind != GONE_IMPORT_KIND,
                kind != GONE_NAME_KIND,
                plain.is_none(),
                is_circumstance(kind),
                vague,
                kind_rank(kind),
            )
        });
    let Some(lead) = lead else {
        return risk.to_string();
    };
    let cause = impact
        .reason_grades
        .get(lead)
        .and_then(|grade| grade.plain.as_deref())
        .unwrap_or(lead);
    match impact.risk_reasons.len().saturating_sub(1) {
        0 => format!("{risk}: {cause}"),
        others => format!("{risk}: {cause} (+{others} more)"),
    }
}

/// Class-aware recovery actions (B5). RO/permission must not lead with Class C.
pub(crate) fn next_actions_for_class(class: NotReadyErrorClass) -> Vec<String> {
    match class {
        NotReadyErrorClass::PermissionDenied => vec![
            "Set LEDGERFUL_STATE_DIR to a populated .ledgerful directory if the override is wrong"
                .to_string(),
            "Re-run outside pure RO sandbox (`--sandbox workspace-write` or unrestricted)"
                .to_string(),
            "Continue git-only review (ledgerful grounding unavailable under pure RO)".to_string(),
        ],
        NotReadyErrorClass::MissingDb => vec![
            "In a writable environment: ledgerful init".to_string(),
            "Then re-run ledgerful change-context --json".to_string(),
        ],
        NotReadyErrorClass::SchemaStale => vec![
            "In a writable environment: upgrade/migrate state (e.g. ledgerful update --migrate)"
                .to_string(),
            "Then re-run ledgerful change-context --json".to_string(),
        ],
        NotReadyErrorClass::LayoutUnavailable => vec![
            "Fix cwd / ensure a git repository is discoverable (`git init` in a new project)"
                .to_string(),
            "Continue git-only review if layout cannot be resolved".to_string(),
        ],
        NotReadyErrorClass::Other => vec![
            "ledgerful doctor --json".to_string(),
            "ledgerful init".to_string(),
            "ledgerful index --incremental".to_string(),
        ],
    }
}

/// The read list and what its limit left out.
pub(crate) struct ReadSet {
    pub entries: Vec<ReadSetEntry>,
    pub capped: bool,
    /// Entries before the limit.
    pub total: usize,
    pub changed_left_out: usize,
    /// `gone_import` and `blast` entries that the limit cut.
    pub dependents_left_out: usize,
}

/// The changed files, the files that depend on them (`gone_import`, `blast`)
/// and the usual partners, in this order.
///
/// When the changed files and the dependents do not fit together, the
/// dependents get up to half of `max_files`, rounded up, so that changed files
/// cannot fill the list. A changed file keeps the last place. Room that a group
/// does not need goes to the others: changed, dependents, partners.
pub(crate) fn build_read_set(
    impact: &ImpactPacket,
    max_files: usize,
    coupling_threshold: f32,
    path_mode: &str,
) -> ReadSet {
    let max_files = max_files.max(1);
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let entry = |path: String, reason: &str, priority: u32, why: Option<ReadSetWhy>| ReadSetEntry {
        path,
        reason: reason.to_string(),
        priority,
        why,
    };

    // Priority 1: changed files (stable path sort already on packet after finalize)
    let mut paths: Vec<String> = impact
        .changes
        .iter()
        .map(|c| normalize_path(&c.path))
        .collect();
    paths.sort();
    paths.dedup();
    let mut changed: Vec<ReadSetEntry> = paths
        .into_iter()
        .filter(|path| seen.insert(path.clone()))
        .map(|path| entry(path, "changed", 1, None))
        .collect();

    // Priority 2: files that import a file that is gone, then blast must-touch
    let mut gone = gone_links(impact);
    let mut dependents: Vec<ReadSetEntry> = Vec::new();
    for path in gone_importers(impact) {
        if seen.insert(path.clone()) {
            let why = gone.remove(&path);
            dependents.push(entry(path, "gone_import", 2, why));
        }
    }
    if let Some(ref blast) = impact.blast_radius {
        let links = blast.file_links();
        for path in blast.read_order() {
            if seen.insert(path.clone()) {
                let link = links.get(&path);
                let called = link.is_some_and(|l| l.edge.hop == 1 && l.edge.is_sure());
                let outside = blast.outside_uses.get(&path);
                let why = match outside {
                    Some(used) if !called => Some(ReadSetWhy {
                        symbol: Some(used.symbol.clone()),
                        line: used.line,
                        // Only sure uses are stored.
                        link: Some(ConfidenceClass::Resolved),
                        hop: Some(1),
                        more: used.more + link.map_or(0, |link| link.more + 1),
                        ..Default::default()
                    }),
                    _ => link.map(|link| ReadSetWhy {
                        symbol: Some(link.edge.to_symbol.clone()),
                        used_by: Some(link.edge.from_symbol.clone()),
                        line: link.edge.from_line,
                        link: Some(link.edge.confidence_class),
                        hop: Some(link.edge.hop),
                        written: None,
                        more: link.more + outside.map_or(0, |used| used.more + 1),
                    }),
                };
                dependents.push(entry(path, "blast", 2, why));
            }
        }
    }

    // Priority 3: temporal coupling partners above threshold (code-mode demotion)
    let touched = crate::impact::temporal::TouchedPaths::of(&impact.changes);
    let mut partners: Vec<String> = Vec::new();
    for tc in &impact.temporal_couplings {
        if tc.score < coupling_threshold {
            continue;
        }
        let Some(partner) = touched.untouched_partner(tc) else {
            continue;
        };
        let a = normalize_path(&tc.file_a);
        let b = normalize_path(partner);
        if !crate::impact::path_class::should_demote_pair(&a, &b, path_mode) {
            partners.push(b);
        }
    }
    partners.sort();
    partners.dedup();
    let mut temporal: Vec<ReadSetEntry> = partners
        .into_iter()
        .filter(|path| seen.insert(path.clone()))
        .map(|path| entry(path, "temporal", 3, None))
        .collect();

    let (all_changed, all_dependents) = (changed.len(), dependents.len());
    let total = all_changed + all_dependents + temporal.len();
    let share = max_files.div_ceil(2).min(max_files - 1);
    changed.truncate(max_files - all_dependents.min(share));
    dependents.truncate(max_files - changed.len());
    temporal.truncate(max_files - changed.len() - dependents.len());

    let changed_left_out = all_changed - changed.len();
    let dependents_left_out = all_dependents - dependents.len();
    let mut entries = changed;
    entries.append(&mut dependents);
    entries.append(&mut temporal);
    ReadSet {
        entries,
        capped: total > max_files,
        total,
        changed_left_out,
        dependents_left_out,
    }
}

/// Why each importer of [`gone_importers`] is listed: the first import or name
/// that is gone, and how many others it has.
fn gone_links(impact: &ImpactPacket) -> BTreeMap<String, ReadSetWhy> {
    let basis = &impact.change_basis;
    let imports = basis
        .gone_imports
        .iter()
        .map(|gone| (&gone.importer, None, &gone.written));
    let names = basis
        .gone_names
        .iter()
        .map(|gone| (&gone.importer, Some(&gone.name), &gone.written));
    let mut links: BTreeMap<String, ReadSetWhy> = BTreeMap::new();
    for (importer, symbol, written) in imports.chain(names) {
        links
            .entry(importer.clone())
            .and_modify(|why| why.more += 1)
            .or_insert_with(|| ReadSetWhy {
                symbol: symbol.cloned(),
                written: Some(written.clone()),
                ..Default::default()
            });
    }
    links
}

/// The files that import a file or a name that is gone, each once, the first
/// ones first.
fn gone_importers(impact: &ImpactPacket) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let basis = &impact.change_basis;
    basis
        .gone_imports
        .iter()
        .map(|gone| &gone.importer)
        .chain(basis.gone_names.iter().map(|gone| &gone.importer))
        .filter(|importer| seen.insert(importer.as_str()))
        .cloned()
        .collect()
}

pub(crate) fn normalize_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub(crate) fn normalize_path_str(path: &str) -> String {
    path.replace('\\', "/")
}

pub(crate) fn risk_level_str(level: RiskLevel) -> &'static str {
    match level {
        RiskLevel::Low => "low",
        RiskLevel::Medium => "medium",
        RiskLevel::High => "high",
    }
}

fn reason_limit(detail: ChangeContextDetail) -> usize {
    match detail {
        ChangeContextDetail::Minimal => 5,
        ChangeContextDetail::Standard => 20,
    }
}

/// The plain cut, for `analysisWarnings`.
pub(crate) fn trim_reasons(reasons: &[String], detail: ChangeContextDetail) -> Vec<String> {
    reasons.iter().take(reason_limit(detail)).cloned().collect()
}

/// The risk reasons that the packet lists, and how many it leaves out.
pub(crate) struct SelectedReasons {
    pub(crate) chosen: Vec<String>,
    /// `None` when every reason is listed.
    pub(crate) omitted: Option<usize>,
}

/// Reasons of each kind, keyed by the rank and name of the kind.
type Kinds<'a> = BTreeMap<(u8, &'a str), Vec<&'a String>>;

/// All reasons as they are when they fit: they come strongest first. Otherwise
/// the levels are filled in that order. Within a level the kinds take turns by
/// rank, first those that say what the change did, then the circumstances in
/// the places that are left.
pub(crate) fn select_risk_reasons(
    reasons: &[String],
    grades: &BTreeMap<String, RiskReason>,
    detail: ChangeContextDetail,
) -> SelectedReasons {
    let limit = reason_limit(detail);
    if reasons.len() <= limit {
        return SelectedReasons {
            chosen: reasons.to_vec(),
            omitted: None,
        };
    }
    let level_of = |reason: &str| grades.get(reason).map_or(RiskLevel::Medium, |r| r.level);
    let mut chosen = Vec::new();
    for level in [RiskLevel::High, RiskLevel::Medium, RiskLevel::Low] {
        let mut changes = Kinds::new();
        let mut circumstances = Kinds::new();
        for reason in reasons.iter().filter(|reason| level_of(reason) == level) {
            let kind = reason_kind(reason);
            let group = if is_circumstance(kind) {
                &mut circumstances
            } else {
                &mut changes
            };
            group
                .entry((kind_rank(kind), kind))
                .or_default()
                .push(reason);
        }
        chosen.extend(take_turns(&changes, limit.saturating_sub(chosen.len())));
        chosen.extend(take_turns(
            &circumstances,
            limit.saturating_sub(chosen.len()),
        ));
    }
    let omitted = Some(reasons.len().saturating_sub(chosen.len()));
    SelectedReasons { chosen, omitted }
}

/// The text before the first `: `, without the ` in {file}` that some kinds name.
/// All ADR lines are one kind, so that several ADRs do not fill the list.
pub(crate) fn reason_kind(reason: &str) -> &str {
    const ADR: &str = "Change touches entity governed by ADR";
    if reason.starts_with(ADR) {
        return ADR;
    }
    let kind = reason.split_once(": ").map_or(reason, |(kind, _)| kind);
    kind.split_once(" in ").map_or(kind, |(kind, _)| kind)
}

/// Whether a kind of reason describes the surroundings, not the edit itself, or
/// only counts others.
fn is_circumstance(kind: &str) -> bool {
    matches!(
        kind,
        "High temporal coupling" | "High volume" | "Moderate volume" | "Advisory"
    ) || kind.starts_with("(escalated due to ")
        || kind.starts_with(".. and ")
}

/// Where a kind comes in a turn: 1 something is gone or changed its shape,
/// 2 what the code offers, 3 anything else that the change did, such as to an
/// `Internal symbol`, 4 what surrounds the change.
pub(crate) fn kind_rank(kind: &str) -> u8 {
    // These carry no weight, so not even a removal goes ahead.
    if kind.starts_with("Development dependency ") {
        return 3;
    }
    // Not even a removal may take the place of a public one.
    if kind.starts_with("Internal ") {
        return 3;
    }
    let gone = [" removed", " removal", " deleted"];
    let offered = [
        "Public symbol",
        "Public API",
        "Entry point",
        "Handler",
        "Data model",
        "Code outside known symbols changed",
        "Private code changed",
        "Cross-service change",
    ];
    if gone.iter().any(|end| kind.ends_with(end))
        || matches!(
            kind,
            "Signature changed" | "Protected path hit" | "WARNING" | "Could not be read"
        )
        || kind == GONE_IMPORT_KIND
        || kind == GONE_NAME_KIND
    {
        1
    } else if offered.iter().any(|start| kind.starts_with(start)) {
        2
    } else if matches!(
        kind,
        "Structurally coupled"
            | "High centrality"
            | "Change touches entity governed by ADR"
            | "Stale architectural context"
    ) {
        4
    } else {
        3
    }
}

/// The first reason of each kind, then the second of each, up to `limit`.
fn take_turns(kinds: &Kinds<'_>, limit: usize) -> Vec<String> {
    let turns = kinds.values().map(Vec::len).max().unwrap_or(0);
    (0..turns)
        .flat_map(|turn| {
            kinds
                .values()
                .filter_map(move |group| group.get(turn).copied())
        })
        .take(limit)
        .cloned()
        .collect()
}

/// Prefer impact-attached gaps (shared orchestrator seeds); else recompute.
pub(crate) fn summarize_test_coverage(
    storage: &StorageManager,
    impact: &ImpactPacket,
) -> TestCoverageSummary {
    use crate::impact::enrichment::blast::resolve_seeds;
    use crate::impact::enrichment::test_gaps::{
        TestGapsOpts, compute_change_set_test_gaps_from_seeds,
    };

    if let Some(ref gaps) = impact.test_gaps {
        return gaps.clone();
    }

    let conn = storage.get_connection();
    let opts = TestGapsOpts {
        head_hash: impact.head_hash.clone(),
    };
    match resolve_seeds(impact, conn) {
        Ok(seeds) => compute_change_set_test_gaps_from_seeds(conn, &seeds, &opts),
        Err(_) => crate::impact::enrichment::test_gaps::TestGapsReport::unavailable(),
    }
}

/// Prefer impact-attached affected flows (single compute on impact path); else recompute.
/// Detail-aware sample: Minimal → 5 flows, Standard → 10. Counts pass through full report.
pub(crate) fn summarize_affected_flows(
    storage: &StorageManager,
    impact: &ImpactPacket,
    detail: ChangeContextDetail,
) -> AffectedFlowsSummary {
    use crate::impact::enrichment::affected_flows::{
        AffectedFlowsOpts, AffectedFlowsReport, EditedSymbols, FLOWS_CAP,
        compute_packet_affected_flows,
    };

    let sample_cap = match detail {
        ChangeContextDetail::Minimal => AFFECTED_FLOWS_SAMPLE_MINIMAL,
        ChangeContextDetail::Standard => AFFECTED_FLOWS_SAMPLE_STANDARD,
    };

    let mut report = if let Some(ref flows) = impact.affected_flows {
        flows.clone()
    } else {
        let conn = storage.get_connection();
        let opts = AffectedFlowsOpts {
            head_hash: impact.head_hash.clone(),
        };
        compute_packet_affected_flows(conn, impact, &opts)
            .unwrap_or_else(|_| AffectedFlowsReport::unavailable())
    };

    // Token budget: sample only; flowCount/flowTotal stay full-report counts.
    if report.flows.len() > sample_cap {
        let edited = EditedSymbols::of(impact);
        report.flows.sort_by_cached_key(|flow| edited.rank(flow));
        report.flows.truncate(sample_cap);
        report.flow_capped = true;
        // Nothing to lead with when no function is known to be edited.
        let order = match report.flows.first().map(|flow| edited.rank(flow)) {
            Some(0) => ", edited handlers first",
            Some(1) => ", callers of edited functions first",
            _ => "",
        };
        report.notes.push(format!(
            "{sample_cap} of {} routes shown{order}; `ledgerful scan --impact --json` lists up to {FLOWS_CAP}.",
            report.flow_total
        ));
    }
    report
}

/// True when impact analysis had changed symbols and no caller data at all, so
/// an empty blast radius means "unknown", not "nothing is affected".
pub(crate) fn call_graph_missing(impact: &ImpactPacket) -> bool {
    has_blast_note(impact, NO_CALL_GRAPH_NOTE)
}

/// True when the call graph was built and files were indexed again since.
pub(crate) fn call_graph_incomplete(impact: &ImpactPacket) -> bool {
    has_blast_note(impact, INCOMPLETE_CALL_GRAPH_NOTE)
}

fn has_blast_note(impact: &ImpactPacket, wanted: &str) -> bool {
    impact
        .blast_radius
        .as_ref()
        .is_some_and(|blast| blast.honesty_notes.iter().any(|note| note == wanted))
}

pub(crate) fn compose_summary(
    status: &str,
    has_file_changes: bool,
    impact: &ImpactPacket,
    ledger: &LedgerSection,
    doctor: &DoctorSection,
    change_hints: Option<&crate::impact::enrichment::change_hints::ChangeHintsReport>,
) -> String {
    match status {
        "empty" => "No file changes and no pending ledger transactions.".to_string(),
        "ready" if !has_file_changes && ledger.pending_count.is_some_and(|n| n > 0) => {
            format!(
                "No file changes; {} pending ledger transaction(s).",
                ledger.pending_count.unwrap_or_default()
            )
        }
        "ready" => {
            let risk = risk_level_str(impact.risk_level);
            // Without a current report, `false` would read as a failed check.
            let health = match doctor_report_gap(&doctor.status) {
                Some(gap) => format!("doctor health report {gap}"),
                None => format!("doctor.readyForPublish={}", doctor.ready_for_publish),
            };
            let open = match ledger.pending_count {
                Some(count) => format!("ledger.pending={count}"),
                None => "the open transactions could not be read".to_string(),
            };
            let mut s = format!(
                "{} changed file(s), risk={}, {health}, {open}.",
                impact.changes.len(),
                risk
            );
            if let Some(hints) = change_hints
                && hints.kind
                    == crate::impact::enrichment::change_hints::ChangeHintsKind::Greenfield
            {
                use crate::impact::enrichment::change_hints::format_summary_prefixes;
                let prefixes = format_summary_prefixes(&hints.new_package_prefixes, 3);
                let clause = if prefixes.is_empty() {
                    format!(
                        " greenfield-ish ({} added / {} total).",
                        hints.added_count, hints.total_changed
                    )
                } else {
                    format!(
                        " greenfield-ish ({} added / {} total; prefixes: {prefixes}).",
                        hints.added_count, hints.total_changed
                    )
                };
                s.push_str(&clause);
            }
            if call_graph_missing(impact) {
                s.push_str(" Callers are unknown: the index has no call graph.");
            } else {
                if call_graph_incomplete(impact) {
                    s.push_str(" Callers may be missing: the call graph is incomplete.");
                }
                if has_blast_note(impact, JAVA_CALLERS_UNKNOWN_NOTE) {
                    s.push(' ');
                    s.push_str(JAVA_CALLERS_UNKNOWN_NOTE);
                }
            }
            s
        }
        other => other.to_string(),
    }
}

/// Why there is no current health report, or `None` when there is one.
pub(crate) fn doctor_report_gap(status: &str) -> Option<&'static str> {
    match status {
        "missing" => Some("missing"),
        "stale" => Some("stale"),
        "error" => Some("unreadable"),
        _ => None,
    }
}

pub(crate) fn compose_next_actions(
    status: &str,
    doctor: &DoctorSection,
    ledger: &LedgerSection,
    read_set_capped: bool,
    has_file_changes: bool,
    call_graph_missing: bool,
    change_hints: Option<&crate::impact::enrichment::change_hints::ChangeHintsReport>,
) -> Vec<String> {
    let mut actions = Vec::new();
    if doctor.status == "missing" || doctor.status == "stale" || doctor.status == "error" {
        actions.push("ledgerful doctor --json".to_string());
    }
    // Only when there are actual block findings — not when sidecar is merely missing
    // (readyForPublish=false is a safe default for missing/stale, not a proven block).
    if doctor.block > 0 || (doctor.status == "ok" && !doctor.ready_for_publish) {
        actions.push("resolve doctor block findings before publish".to_string());
    }
    if ledger.pending_count != Some(0) {
        actions.push("ledgerful ledger status --json".to_string());
    }
    if read_set_capped {
        actions.push("ledgerful scan --impact --json".to_string());
    }
    if call_graph_missing {
        actions.push("ledgerful index --analyze-graph".to_string());
    }
    if has_file_changes {
        actions.push("ledgerful verify --scope fast".to_string());
    }
    if let Some(hints) = change_hints
        && hints.kind == crate::impact::enrichment::change_hints::ChangeHintsKind::Greenfield
        && !hints.suggested_tests.is_empty()
    {
        actions.push(GREENFIELD_SUGGESTED_TESTS_ACTION.to_string());
    }
    if status == "empty" {
        actions.push(NO_WORK.to_string());
    }
    actions.sort();
    actions.dedup();
    actions
}

/// Collect mapped hint paths from impact blast `test_hints` (+ optional mappedSample).
pub(crate) fn mapped_paths_from_impact(impact: &ImpactPacket) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    if let Some(ref blast) = impact.blast_radius {
        for hint in &blast.test_hints {
            let path = hint.split("::").next().unwrap_or(hint).trim();
            if !path.is_empty() {
                paths.push(path.replace('\\', "/"));
            }
        }
    }
    if let Some(ref gaps) = impact.test_gaps {
        for sample in &gaps.mapped_sample {
            // mappedSample is source-side; covering paths aren't listed per entry.
            // Keep source file only when it looks like a test path (rare).
            if crate::index::test_mapping::is_test_path(&sample.file) {
                paths.push(sample.file.replace('\\', "/"));
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

/// How much of the change each mapped test file covers, from one read of the
/// links to the changed files.
fn mapped_coverage(
    conn: &Connection,
    impact: &ImpactPacket,
) -> rusqlite::Result<BTreeMap<String, LinkCount>> {
    #[derive(Default)]
    struct Links {
        changed: BTreeSet<i64>,
        other: BTreeSet<i64>,
        symbol_files: BTreeSet<String>,
        whole_files: BTreeSet<String>,
    }

    let mut lookup = SeedLookup::new(conn, &impact.changes)?;
    // True when the symbol's lines changed, or when that is not known.
    let mut symbols: HashMap<i64, bool> = HashMap::new();
    let mut paths: BTreeSet<String> = BTreeSet::new();
    for change in &impact.changes {
        let path = normalize_path(&change.path);
        paths.insert(path.clone());
        if let Some(old) = &change.old_path {
            paths.insert(normalize_path(old));
        }
        for symbol in change.symbols.iter().flatten().filter(|s| s.is_indexed()) {
            let edited = impact.symbol_change(change, symbol) != Some(SymbolChange::Unchanged);
            for seed in lookup.rows(&path, symbol)? {
                *symbols.entry(seed.symbol_id).or_default() |= edited;
            }
        }
    }
    if paths.is_empty() {
        return Ok(BTreeMap::new());
    }

    let placeholders = vec!["?"; paths.len()].join(", ");
    let mut stmt = conn.prepare(&format!(
        "SELECT DISTINCT pf_test.file_path, tm.tested_symbol_id, pf_tested.file_path
         FROM test_mapping tm
         JOIN project_files pf_test ON tm.test_file_id = pf_test.id
         JOIN project_files pf_tested ON tm.tested_file_id = pf_tested.id
         WHERE pf_tested.file_path IN ({placeholders})"
    ))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(paths.iter()), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<i64>>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;

    let mut rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    let tested_paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    for link in crate::index::unnamed_tests::by_tested_files(conn, &tested_paths)? {
        rows.push((link.test_file, Some(link.symbol_id), link.tested_file));
    }

    let mut by_test: BTreeMap<String, Links> = BTreeMap::new();
    for (test_file, symbol_id, tested_file) in rows {
        let test_file = normalize_path_str(&test_file);
        match symbol_id {
            None => {
                let links = by_test.entry(test_file).or_default();
                links.whole_files.insert(tested_file);
            }
            Some(id) => {
                // A symbol that is not part of the change counts for nothing.
                let Some(&edited) = symbols.get(&id) else {
                    continue;
                };
                let links = by_test.entry(test_file).or_default();
                links.symbol_files.insert(tested_file);
                if edited {
                    links.changed.insert(id);
                } else {
                    links.other.insert(id);
                }
            }
        }
    }

    Ok(by_test
        .into_iter()
        .map(|(test_file, links)| {
            let whole_only = links.whole_files.difference(&links.symbol_files).count();
            let count = LinkCount {
                changed: links.changed.len() + whole_only,
                other: links.other.len(),
            };
            (test_file, count)
        })
        .collect())
}

/// Changed files whose changed symbols are all tests or parts of a test module.
fn test_only_files(impact: &ImpactPacket) -> BTreeSet<String> {
    let mut files = BTreeSet::new();
    for change in primary_changes(&impact.changes) {
        // Code outside the symbols, or a removed item, is not known to be a test.
        if change.status != "Added"
            && impact
                .symbol_comparison(change)
                .is_some_and(|c| c.outside_changed || !c.missing.is_empty())
        {
            continue;
        }
        let Some(symbols) = change.symbols.as_ref() else {
            continue;
        };
        let test_modules: Vec<&Symbol> = symbols
            .iter()
            .filter(|s| {
                s.kind == SymbolKind::Module
                    && s.metadata.get("cfg").is_some_and(|c| c == "#[cfg(test)]")
            })
            .collect();
        let is_test = |s: &Symbol| {
            s.metadata.get("test").is_some_and(|t| t == "true")
                || test_modules.iter().any(|&module| encloses(module, s))
        };
        // A module changes with every symbol in it.
        let mut edited = symbols
            .iter()
            .filter(|s| {
                s.kind != SymbolKind::Module
                    && matches!(
                        impact.symbol_change(change, s),
                        Some(SymbolChange::Modified | SymbolChange::Added)
                    )
            })
            .peekable();
        if edited.peek().is_some() && edited.all(is_test) {
            files.insert(normalize_path(&change.path));
        }
    }
    files
}

pub(crate) fn compute_change_hints_for_impact(
    impact: &ImpactPacket,
    project_root: &Path,
    conn: &Connection,
) -> crate::impact::enrichment::change_hints::ChangeHintsReport {
    use crate::impact::enrichment::change_hints::{ChangeHintsOpts, compute_change_hints};
    let opts = ChangeHintsOpts {
        project_root: Some(project_root.to_path_buf()),
        mapped_hint_paths: mapped_paths_from_impact(impact),
        mapped_coverage: mapped_coverage(conn, impact).unwrap_or_else(|e| {
            tracing::warn!("Failed to count the links to tests: {e}");
            BTreeMap::new()
        }),
        test_only_files: test_only_files(impact),
    };
    compute_change_hints(&impact.changes, &opts)
}

/// Read doctor-results.json sidecar (present-tense workspace).
pub(crate) fn read_doctor_section(layout: &Layout) -> DoctorSection {
    let path = layout.state_subdir().join("doctor-results.json");
    match std::fs::read_to_string(path.as_std_path()) {
        Ok(contents) => parse_doctor_sidecar(&contents, path.as_std_path()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => DoctorSection {
            status: "missing".to_string(),
            ready_for_publish: false,
            block: 0,
            warn: 0,
            info: 0,
            top_findings: Vec::new(),
        },
        Err(e) => {
            tracing::warn!("Failed to read doctor-results.json: {e}");
            DoctorSection {
                status: "error".to_string(),
                ready_for_publish: false,
                block: 0,
                warn: 0,
                info: 0,
                top_findings: Vec::new(),
            }
        }
    }
}

pub(crate) fn parse_doctor_sidecar(contents: &str, path: &Path) -> DoctorSection {
    let error_section = || DoctorSection {
        status: "error".to_string(),
        ready_for_publish: false,
        block: 0,
        warn: 0,
        info: 0,
        top_findings: Vec::new(),
    };

    let json: serde_json::Value = match serde_json::from_str(contents) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                "Failed to parse doctor-results.json at {}: {e}",
                path.display()
            );
            return error_section();
        }
    };

    // Require production sidecar shape (doctor write_doctor_results). Incomplete
    // objects must not default to readyForPublish=true (false-green).
    let Some(block) = json.get("block").and_then(|v| v.as_u64()) else {
        tracing::warn!(
            "doctor-results.json missing numeric 'block' at {}",
            path.display()
        );
        return error_section();
    };
    let Some(warn) = json.get("warn").and_then(|v| v.as_u64()) else {
        tracing::warn!(
            "doctor-results.json missing numeric 'warn' at {}",
            path.display()
        );
        return error_section();
    };
    let Some(info) = json.get("info").and_then(|v| v.as_u64()) else {
        tracing::warn!(
            "doctor-results.json missing numeric 'info' at {}",
            path.display()
        );
        return error_section();
    };
    let Some(ready) = json.get("readyForPublish").and_then(|v| v.as_bool()) else {
        tracing::warn!(
            "doctor-results.json missing boolean 'readyForPublish' at {}",
            path.display()
        );
        return error_section();
    };

    let mut top_findings = Vec::new();
    if let Some(arr) = json.get("findings").and_then(|v| v.as_array()) {
        for f in arr.iter().take(5) {
            let code = f
                .get("code")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();
            let severity = f
                .get("severity")
                .and_then(|v| v.as_str())
                .unwrap_or("info")
                .to_string();
            let message = f
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            // Forward remediation only when present; never invent a value.
            let remediation = f
                .get("remediation")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            top_findings.push(DoctorTopFinding {
                code,
                severity,
                message,
                remediation,
            });
        }
    }

    let status = if is_doctor_stale(&json, path) {
        "stale".to_string()
    } else {
        "ok".to_string()
    };

    DoctorSection {
        status,
        ready_for_publish: ready,
        block,
        warn,
        info,
        top_findings,
    }
}

pub(crate) fn is_doctor_stale(json: &serde_json::Value, path: &Path) -> bool {
    if let Some(ts) = json.get("timestamp").and_then(|v| v.as_str())
        && let Ok(parsed) = DateTime::parse_from_rfc3339(ts)
    {
        let age = Utc::now().signed_duration_since(parsed.with_timezone(&Utc));
        return age > Duration::hours(DOCTOR_STALE_AFTER_HOURS);
    }
    // Fallback: file mtime
    if let Ok(meta) = std::fs::metadata(path)
        && let Ok(modified) = meta.modified()
    {
        let modified: DateTime<Utc> = modified.into();
        let age = Utc::now().signed_duration_since(modified);
        return age > Duration::hours(DOCTOR_STALE_AFTER_HOURS);
    }
    false
}

/// In-process pending ledger list (present-tense workspace).
///
/// On DB read failure the count is unknown (0871) and a warning says why.
pub(crate) fn read_ledger_section_with_warnings(
    layout: &Layout,
    storage: &StorageManager,
    config: &Config,
) -> (LedgerSection, Vec<String>) {
    let _ = (layout, config);
    let mut warnings = Vec::new();
    let pending = {
        let db = crate::ledger::db::LedgerDb::new(storage.get_connection());
        match db.get_all_pending() {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!("Failed to read pending ledger transactions: {e}");
                warnings.push(format!(
                    "ledger pending read failed; pendingCount is unknown: {e}"
                ));
                return (LedgerSection::unreadable(), warnings);
            }
        }
    };

    let mut active_tx: Vec<ActiveTxEntry> = pending
        .iter()
        .map(|t| ActiveTxEntry {
            tx_id: t.tx_id.clone(),
            entity: t.entity.clone(),
            category: t.category.to_string(),
        })
        .collect();
    active_tx.sort_by(|a, b| a.tx_id.cmp(&b.tx_id));

    (
        LedgerSection {
            pending_count: Some(active_tx.len()),
            active_tx,
        },
        warnings,
    )
}

/// Helper for tests/MCP: open layout from cwd and build packet.
///
/// Soft-opens existing `ledger.db` read-only (B6) before write init.
/// Layout/storage failures return `Ok(not_ready)` with B5 class (mirrors CLI).
pub fn build_change_context_from_cwd(opts: &ChangeContextOpts) -> Result<ChangeContextPacket> {
    let layout = match crate::commands::helpers::get_layout() {
        Ok(l) => l,
        Err(e) => {
            return Ok(not_ready_packet(
                format!("layout unavailable: {e}"),
                opts.base_ref.clone(),
                DoctorSection {
                    status: "missing".into(),
                    ready_for_publish: false,
                    block: 0,
                    warn: 0,
                    info: 0,
                    top_findings: vec![],
                },
                LedgerSection::unreadable(),
                NotReadyErrorClass::LayoutUnavailable,
            ));
        }
    };
    let config = crate::config::load::load_config(&layout).unwrap_or_default();
    let storage = match open_storage_for_change_context(&layout) {
        Ok(s) => s,
        Err((e, class)) => {
            let mut packet = not_ready_packet(
                storage_unavailable_reason(&e, class),
                opts.base_ref.clone(),
                read_doctor_section(&layout),
                LedgerSection::unreadable(),
                class,
            );
            advise_on_damage(&mut packet, &e, &layout);
            return Ok(packet);
        }
    };
    let packet = build_change_context(opts, &layout, &storage, &config)?;
    let _ = storage.shutdown();
    Ok(packet)
}
