use crate::commands::dx1_templates::write_cedar_template;
use crate::commands::helpers::get_layout;
use crate::output::empty::EmptyReason;
use crate::output::table::{
    Table, arrow_with_style, em_dash_with_style, resolve_table_style, truncate_chars,
};
use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use crate::util::term::prompt_yes_no;
use camino::Utf8Path;
use clap::{Args, Subcommand};
use miette::{IntoDiagnostic, Result};
use owo_colors::{OwoColorize, Stream, Style};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};

#[derive(Args, Debug)]
pub struct SecurityArgs {
    #[command(subcommand)]
    pub command: SecuritySubcommands,
}

#[derive(Subcommand, Debug)]
pub enum SecuritySubcommands {
    /// Policies touched by the current diff. --inventory lists every indexed policy
    Impact {
        /// List every indexed policy
        #[arg(long, conflicts_with = "changed")]
        inventory: bool,
        /// Filter by changed policies only
        #[arg(long, conflicts_with = "inventory")]
        changed: bool,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
    /// List security boundaries, roles, and policies
    Boundaries {
        /// Output as JSON
        #[arg(long)]
        json: bool,
        /// Include the URN / authorization-node table (long only).
        /// Clap same-id skip hides global `--verbose`/`-v` on this subcommand
        /// and copies a leading `-v` onto this field; execute keys the table
        /// off argv `--verbose` after `boundaries` so `-v` cannot leak URNs.
        #[arg(long)]
        verbose: bool,
    },
}

/// Extract changed file paths via git status (ignore-filtered) as normalized paths.
///
/// Filter-only: no full impact / federation / cache rewrite (0146).
fn collect_changed_files(layout: &Layout) -> Result<HashSet<String>> {
    let changed: HashSet<String> = crate::git::status::collect_changed_files_for_filter(layout)?
        .iter()
        .map(|c| crate::git::status::normalize_filter_path(&c.path))
        .collect();
    Ok(changed)
}

/// Truncate a string to `max_len` characters, appending a style-aware ellipsis.
fn truncate(s: &str, max_len: usize) -> String {
    truncate_chars(s, max_len, resolve_table_style())
}

/// CG-F35 (requirement #2): is the knowledge graph populated at all? Used to
/// distinguish "the graph was never built / `index --analyze-graph` hasn't
/// run" (a prerequisite problem — recommend indexing) from "the graph is
/// healthy but this repo has zero Cedar policy/principal/action/resource
/// nodes" (a configuration problem — recommend adding policy files, since
/// re-indexing would be a no-op). Mirrors the exact `?[count(n)] := *node{id:
/// n}` probe `doctor.rs`'s graph-state check already uses, so the two
/// surfaces agree on what "graph populated" means.
///
/// 0215-A3: Cozo probe failure is a hard error, not a silent “unbuilt.”
pub(crate) fn graph_has_any_nodes(cozo: &crate::state::storage_cozo::CozoStorage) -> Result<bool> {
    let res = cozo.run_script("?[count(n)] := *node{id: n}")?;
    let populated = res
        .rows
        .first()
        .and_then(|r| r.first())
        .is_some_and(|v| matches!(v, cozo::DataValue::Num(cozo::Num::Int(i)) if *i > 0));
    Ok(populated)
}

const COVERAGE_LIMITATION: &str =
    "Declared Cedar @id coverage only. Daemon auth is Bearer (0090), not a PDP.";

pub(crate) const COVERAGE_PROBE_FAILED_LIMITATION: &str = "Declared Cedar @id coverage only. Daemon auth is Bearer (0090), not a PDP. Coverage probes failed; linkedEndpoints and indexedEndpoints are unavailable.";

fn declared_not_enforced() -> String {
    format!(
        "declared Cedar coverage only {} not runtime enforcement (daemon auth is Bearer).",
        em_dash_with_style(resolve_table_style())
    )
}

/// Declared Cedar coverage counts (CLI impact + CLI boundaries). REST does not emit this.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SecurityCoverage {
    pub policies: usize,
    pub linked_endpoints: usize,
    pub indexed_endpoints: usize,
    pub limitation: String,
}

fn complete_policy_query() -> &'static str {
    "?[id, label, raw, effect, source_file, meta] := *node{id, label, category: 'policy', metadata: meta}, \
     raw = get(meta, 'raw'), \
     effect = get(meta, 'effect'), \
     source_file = get(meta, 'source_file')"
}

/// 0208-C: rows with all five policy metadata strings present.
fn complete_policy_count(cozo: &crate::state::storage_cozo::CozoStorage) -> Result<usize> {
    let res = cozo.run_script(complete_policy_query())?;
    Ok(res
        .rows
        .iter()
        .filter(|row| {
            matches!(
                (row.first(), row.get(1), row.get(2), row.get(3), row.get(4)),
                (
                    Some(cozo::DataValue::Str(_)),
                    Some(cozo::DataValue::Str(_)),
                    Some(cozo::DataValue::Str(_)),
                    Some(cozo::DataValue::Str(_)),
                    Some(cozo::DataValue::Str(_)),
                )
            )
        })
        .count())
}

fn endpoint_node_count(cozo: &crate::state::storage_cozo::CozoStorage) -> Result<usize> {
    let res = cozo.run_script("?[count(n)] := *node{id: n, category: 'endpoint'}")?;
    let n = res
        .rows
        .first()
        .and_then(|r| r.first())
        .and_then(|v| match v {
            cozo::DataValue::Num(cozo::Num::Int(i)) if *i >= 0 => usize::try_from(*i).ok(),
            _ => None,
        })
        .unwrap_or(0);
    Ok(n)
}

/// Unique refined `protected_by` targets that are endpoints (not service/deploy/config/adr).
fn linked_endpoint_count(edges: &[serde_json::Value]) -> usize {
    let mut ids = HashSet::new();
    for edge in edges {
        let relation = edge.get("relation").and_then(|v| v.as_str()).unwrap_or("");
        let category = edge
            .get("target_category")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if relation != "protected_by" || category != "endpoint" {
            continue;
        }
        if let Some(id) = edge.get("target_id").and_then(|v| v.as_str()) {
            ids.insert(id);
        }
    }
    ids.len()
}

fn security_coverage(
    cozo: &crate::state::storage_cozo::CozoStorage,
    refined_edges: &[serde_json::Value],
    policies: usize,
) -> Result<SecurityCoverage> {
    Ok(SecurityCoverage {
        policies,
        linked_endpoints: linked_endpoint_count(refined_edges),
        indexed_endpoints: endpoint_node_count(cozo)?,
        limitation: COVERAGE_LIMITATION.to_string(),
    })
}

fn degraded_impact_coverage(indexed: usize) -> SecurityCoverage {
    SecurityCoverage {
        policies: indexed,
        linked_endpoints: 0,
        indexed_endpoints: 0,
        limitation: COVERAGE_PROBE_FAILED_LIMITATION.to_string(),
    }
}

fn impact_coverage(
    cozo: &crate::state::storage_cozo::CozoStorage,
    indexed: usize,
) -> SecurityCoverage {
    match assemble_security_boundaries(cozo) {
        Ok((_, _, edges, _)) => match security_coverage(cozo, &edges, indexed) {
            Ok(coverage) => coverage,
            Err(e) => {
                tracing::warn!("Coverage probes failed: {e}");
                degraded_impact_coverage(indexed)
            }
        },
        Err(e) => {
            tracing::warn!("Coverage probes failed: {e}");
            degraded_impact_coverage(indexed)
        }
    }
}

fn coverage_json(coverage: &SecurityCoverage) -> Result<serde_json::Value> {
    serde_json::to_value(coverage).into_diagnostic()
}

fn impact_title(changed: bool) -> &'static str {
    if changed {
        "Security Policy Impact"
    } else {
        "Security Policy Inventory"
    }
}

fn impact_scope(changed: bool) -> &'static str {
    if changed { "changed" } else { "inventory" }
}

fn impact_policy_item(
    id: &str,
    label: &str,
    raw: &str,
    effect: &str,
    source_file: &str,
    is_changed: bool,
    (cedar_id, annotations_id): (Option<&str>, Option<&str>),
) -> serde_json::Value {
    let resolved =
        crate::policy::cedar::policy_operator_label(label, cedar_id, annotations_id, Some(raw));
    let mut item = serde_json::json!({
        "id": id,
        "label": resolved,
        "raw": raw,
        "effect": effect,
        "is_changed": is_changed,
        "source_file": source_file,
        "enforcement": "none",
    });
    if let Some((method, path)) = crate::policy::cedar::parse_action_from_policy_raw(raw)
        && let Some(map) = item.as_object_mut()
    {
        map.insert(
            "declaredAction".to_string(),
            serde_json::json!(format!("{method} {path}")),
        );
    }
    item
}

fn inject_impact_envelope(
    output: &mut serde_json::Value,
    changed: bool,
    indexed: usize,
    coverage: &SecurityCoverage,
) -> Result<()> {
    let Some(map) = output.as_object_mut() else {
        return Ok(());
    };
    map.insert("indexedCount".to_string(), serde_json::json!(indexed));
    map.insert(
        "scope".to_string(),
        serde_json::json!(impact_scope(changed)),
    );
    map.insert("authorization".to_string(), serde_json::json!("declared"));
    map.insert("coverage".to_string(), coverage_json(coverage)?);
    Ok(())
}

/// Collect `(method, path_pattern)` routes from the SQLite `api_routes` table
/// (the same surface `ledgerful endpoints` queries). Used by the DX1
/// interactive bootstrap offer to decide whether a Cedar policy template can
/// be generated for the detected routes and, if so, to seed that template.
///
/// Routes are `SELECT DISTINCT`-deduped at the SQL layer (the `api_routes`
/// schema does not enforce uniqueness on `(method, path_pattern)`, so duplicate
/// rows would otherwise produce duplicate `@id`/permit clauses in the emitted
/// Cedar), then defensively deduped again in Rust (sort + dedup by
/// `(method, path)`) as a belt-and-suspenders guard against any caller or
/// future schema path that bypasses the `DISTINCT`. Output is sorted by
/// `(method, path)` for deterministic template emission.
fn collect_detected_routes(conn: &rusqlite::Connection) -> Result<Vec<(String, String)>> {
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT method, path_pattern FROM api_routes ORDER BY method, path_pattern",
        )
        .into_diagnostic()?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .into_diagnostic()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .into_diagnostic()?;
    // Defensive dedup: sort then drop consecutive duplicates by (method, path).
    // Belt-and-suspenders in case a future caller bypasses the SQL DISTINCT.
    let mut routes = rows;
    routes.sort_by(|a, b| (a.0.as_str(), a.1.as_str()).cmp(&(b.0.as_str(), b.1.as_str())));
    routes.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
    Ok(routes)
}

fn policy_source_in_diff(source: &str, changed_files: &HashSet<String>) -> bool {
    let Some(rel) = relative_source_file(Some(source)) else {
        return false;
    };
    let key = crate::git::status::normalize_filter_path(std::path::Path::new(&rel));
    changed_files.contains(&key)
}

fn route_file_in_diff(files: &[String], changed_files: &HashSet<String>) -> bool {
    files.iter().any(|file| {
        let key = crate::git::status::normalize_filter_path(std::path::Path::new(file));
        changed_files.contains(&key)
    })
}

fn change_evidence_token(policy_member: bool, route_member: bool) -> Option<&'static str> {
    match (policy_member, route_member) {
        (true, true) => Some("policyFileAndLinkedRoute"),
        (true, false) => Some("policyFile"),
        (false, true) => Some("linkedRoute"),
        (false, false) => None,
    }
}

fn apply_impact_route_fields(
    item: &mut Value,
    evidence: &crate::commands::endpoints::MountEvidence,
    policy_member: bool,
    route_member: bool,
    source_missing: bool,
) {
    let Some(map) = item.as_object_mut() else {
        return;
    };
    map.insert("mountProvenance".to_string(), json!(evidence.provenance));
    if (evidence.provenance == "nest" || evidence.provenance == "literal")
        && let Some(path) = &evidence.mounted_path
    {
        map.insert("mountedPath".to_string(), json!(path));
    }
    if evidence.provenance == "nest"
        && let Some(prefix) = &evidence.mount_prefix
    {
        map.insert("mountPrefix".to_string(), json!(prefix));
    }
    if source_missing {
        map.insert("sourceMissing".to_string(), json!(true));
    }
    if (policy_member || route_member)
        && let Some(token) = change_evidence_token(policy_member, route_member)
    {
        map.insert("changeEvidence".to_string(), json!(token));
    }
}

fn merge_member_mounts(
    members: &[(&str, &crate::commands::endpoints::MountEvidence)],
) -> crate::commands::endpoints::MountEvidence {
    use crate::commands::endpoints::MountEvidence;
    if members.is_empty() {
        return MountEvidence::unknown();
    }
    let mut route_files = Vec::new();
    for (_, evidence) in members {
        route_files.extend(evidence.route_files.iter().cloned());
    }
    route_files.sort();
    route_files.dedup();
    let first_path = members[0].0;
    let one_path = members.iter().all(|(path, _)| *path == first_path);
    let first = members[0].1;
    let same_triple = members.iter().all(|(_, evidence)| {
        evidence.provenance == first.provenance
            && evidence.mount_prefix == first.mount_prefix
            && evidence.mounted_path == first.mounted_path
    });
    if one_path && same_triple {
        MountEvidence {
            provenance: first.provenance,
            mount_prefix: first.mount_prefix.clone(),
            mounted_path: first.mounted_path.clone(),
            route_files,
        }
    } else {
        MountEvidence {
            provenance: "ambiguous",
            mount_prefix: None,
            mounted_path: None,
            route_files,
        }
    }
}

fn execute_impact(
    diff_scope: bool,
    json: bool,
    layout: &crate::state::layout::Layout,
) -> Result<()> {
    let changed_files = collect_changed_files(layout)?;
    let storage = StorageManager::open_read_only(layout)?;
    let mount_rows = crate::commands::endpoints::load_route_mount_rows(storage.get_connection())?;
    let cozo = storage
        .cozo()
        .ok_or_else(|| miette::miette!("CozoDB not available"))?;

    // Query all policy nodes and determine impact in-memory (0208-C 5-tuple).
    let res = cozo.run_script(complete_policy_query())?;

    let mut indexed_rows = Vec::new();
    for row in res.rows {
        if let (
            Some(cozo::DataValue::Str(id)),
            Some(cozo::DataValue::Str(label)),
            Some(cozo::DataValue::Str(raw)),
            Some(cozo::DataValue::Str(effect)),
            Some(cozo::DataValue::Str(source_file)),
        ) = (row.first(), row.get(1), row.get(2), row.get(3), row.get(4))
        {
            let source_norm = source_file.as_str().replace('\\', "/");
            let actions = crate::policy::cedar::parse_actions_from_policy_raw(raw);
            let member_evidence: Vec<crate::commands::endpoints::MountEvidence> = actions
                .iter()
                .map(|(method, action_path)| {
                    crate::commands::endpoints::mount_evidence_for_cedar_action(
                        &mount_rows,
                        method,
                        action_path,
                    )
                })
                .collect();
            let pairs: Vec<(&str, &crate::commands::endpoints::MountEvidence)> = actions
                .iter()
                .zip(member_evidence.iter())
                .map(|((_, action_path), evidence)| (action_path.as_str(), evidence))
                .collect();
            let evidence = merge_member_mounts(&pairs);
            let policy_member = policy_source_in_diff(source_norm.as_str(), &changed_files);
            let route_member = route_file_in_diff(&evidence.route_files, &changed_files);
            let is_changed = policy_member || route_member;
            let meta = row.get(5).and_then(datavalue_json);
            let cedar_id = meta
                .as_ref()
                .and_then(|m| m.get("cedar_id"))
                .and_then(|v| v.as_str());
            let annotations_id = meta.as_ref().and_then(|m| annotations_id(m));
            let mut item = impact_policy_item(
                id,
                label,
                raw,
                effect,
                source_norm.as_str(),
                is_changed,
                (cedar_id, annotations_id),
            );
            let rel = relative_source_file(Some(source_norm.as_str()));
            let source_missing = rel
                .as_deref()
                .is_some_and(|path| !layout.root.join(path).exists());
            apply_impact_route_fields(
                &mut item,
                &evidence,
                policy_member,
                route_member,
                source_missing,
            );
            indexed_rows.push((item, is_changed));
        }
    }
    indexed_rows.sort_by(|a, b| {
        (
            a.0.get("label").and_then(|v| v.as_str()).unwrap_or(""),
            a.0.get("id").and_then(|v| v.as_str()).unwrap_or(""),
        )
            .cmp(&(
                b.0.get("label").and_then(|v| v.as_str()).unwrap_or(""),
                b.0.get("id").and_then(|v| v.as_str()).unwrap_or(""),
            ))
    });
    // 0208-C: indexed = rows with complete policy metadata (matches display
    // loop), not raw query row count.
    let indexed = indexed_rows.len();
    let displayed: Vec<_> = indexed_rows
        .into_iter()
        .filter(|(_, is_changed)| !diff_scope || *is_changed)
        .map(|(item, _)| item)
        .collect();

    let coverage = impact_coverage(cozo, indexed);
    let note = crate::index::derived_rows::note(
        storage.get_connection(),
        &[crate::index::derived_rows::DerivedTable::ApiRoutes],
    );

    if displayed.is_empty() {
        let on_disk = crate::commands::surfaces::repo_root_cedar_present(&layout.root);
        let (reason, message) = if indexed > 0 && diff_scope {
            (
                crate::output::empty::EmptyReason::CleanDiff,
                "No changed policies found in the current diff.".to_string(),
            )
        } else if on_disk {
            // 0208-B: disk first — never "Add Cedar" when files exist.
            (
                crate::output::empty::EmptyReason::NoIndexedData,
                "Cedar files on disk but not in the graph. Run `ledgerful index --analyze-graph`."
                    .to_string(),
            )
        } else if !graph_has_any_nodes(cozo)? {
            (
                crate::output::empty::EmptyReason::NoIndexedData,
                "Knowledge graph has not been built yet. Run `ledgerful index --analyze-graph` first, \
                 then add Cedar policy files to 'policies/' if this repo uses Cedar."
                    .to_string(),
            )
        } else {
            (
                crate::output::empty::EmptyReason::NoMatches,
                "Knowledge graph is populated, but no Cedar policy/principal/action/resource nodes exist. \
                 This repo has no Cedar policy files configured — add them under 'policies/' and run \
                 `ledgerful index --analyze-graph` to populate this surface."
                    .to_string(),
            )
        };
        // With route rows missing, "no changed policies" is not known.
        let (reason, message) = match &note {
            Some(note) if reason == crate::output::empty::EmptyReason::CleanDiff => {
                (crate::output::empty::EmptyReason::StaleIndex, note.clone())
            }
            _ => (reason, message),
        };
        if json {
            let mut output =
                crate::output::empty::format_json_empty_state(displayed, "impacted", || {
                    (reason, message)
                });
            inject_impact_envelope(&mut output, diff_scope, indexed, &coverage)?;
            if let Some(note) = &note {
                crate::output::empty::attach_index_note(&mut output, note);
            }
            crate::output::json::emit(&output)?;
        } else {
            println!(
                "{}",
                impact_title(diff_scope)
                    .if_supports_color(Stream::Stdout, |s| s.style(Style::new().bold().red()))
            );
            println!(
                "{}",
                format!("  {message}").if_supports_color(Stream::Stdout, |s| s.dimmed())
            );
            if indexed > 0 && diff_scope {
                println!(
                    "  {} of {} policies match changed files",
                    displayed
                        .len()
                        .to_string()
                        .if_supports_color(Stream::Stdout, |s| s
                            .style(Style::new().yellow().bold())),
                    indexed
                        .to_string()
                        .if_supports_color(Stream::Stdout, |s| s.bold()),
                );
                // 0874: "0 of N" is a claim about declared coverage too.
                println!(
                    "{}",
                    declared_not_enforced().if_supports_color(Stream::Stdout, |s| s.dimmed())
                );
            }
            if let Some(note) = note.as_ref().filter(|note| **note != message) {
                println!("  {note}");
            }
        }
    } else if json {
        let mut output =
            crate::output::empty::format_json_empty_state(displayed, "impacted", || {
                (crate::output::empty::EmptyReason::NoMatches, String::new())
            });
        inject_impact_envelope(&mut output, diff_scope, indexed, &coverage)?;
        if let Some(note) = &note {
            crate::output::empty::attach_index_note(&mut output, note);
        }
        crate::output::json::emit(&output)?;
    } else {
        println!(
            "{}",
            impact_title(diff_scope)
                .if_supports_color(Stream::Stdout, |s| s.style(Style::new().bold().red()))
        );
        println!(
            "{}",
            declared_not_enforced().if_supports_color(Stream::Stdout, |s| s.dimmed())
        );
        let mut table = Table::new();
        table.set_header(vec!["Policy", "Source", "Effect", "Changed?"]);

        let mut changed_count = 0usize;
        for item in &displayed {
            let is_changed = item["is_changed"].as_bool().unwrap_or(false);
            if is_changed {
                changed_count += 1;
            }
            table.add_row(vec![
                item["label"].as_str().unwrap_or("").to_string(),
                item["source_file"].as_str().unwrap_or_default().to_string(),
                item["effect"].as_str().unwrap_or_default().to_string(),
                if is_changed {
                    "YES"
                        .if_supports_color(Stream::Stdout, |s| {
                            s.style(Style::new().yellow().bold())
                        })
                        .to_string()
                } else {
                    "NO".to_string()
                },
            ]);
        }

        println!("{}", table);
        if diff_scope {
            println!(
                "  {} of {} policies match changed files",
                displayed
                    .len()
                    .to_string()
                    .if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold())),
                indexed
                    .to_string()
                    .if_supports_color(Stream::Stdout, |s| s.bold()),
            );
        } else {
            println!(
                "  {} indexed policies (inventory); {} changed by this diff.",
                indexed
                    .to_string()
                    .if_supports_color(Stream::Stdout, |s| s.bold()),
                changed_count
                    .to_string()
                    .if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold())),
            );
        }
        if let Some(note) = &note {
            println!("  {note}");
        }
    }

    Ok(())
}

fn datavalue_as_str(v: &cozo::DataValue) -> Option<&str> {
    match v {
        cozo::DataValue::Str(s) => Some(s.as_ref()),
        _ => None,
    }
}

fn datavalue_json(v: &cozo::DataValue) -> Option<serde_json::Value> {
    match v {
        cozo::DataValue::Json(j) => serde_json::to_value(j).ok(),
        _ => None,
    }
}

fn annotations_id(meta: &serde_json::Value) -> Option<&str> {
    meta.get("annotations")
        .and_then(|a| a.get("id"))
        .and_then(|v| v.as_str())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PolicyMeta {
    source_file: Option<String>,
    effect: Option<String>,
}

/// Shared CLI/REST assembly: resolved `@id` labels + method-safe, `/api`-preferred edges.
/// Fourth channel is CLI-only policy metadata keyed by policy node id (URN).
pub(crate) type BoundaryAssembly = (
    BTreeMap<String, usize>,
    Vec<Value>,
    Vec<Value>,
    BTreeMap<String, PolicyMeta>,
);

pub(crate) fn assemble_security_boundaries(
    cozo: &crate::state::storage_cozo::CozoStorage,
) -> Result<BoundaryAssembly> {
    let auth_res = cozo.run_script(
        "?[id, label, category, metadata] := *node{id, label, category, metadata}, \
         category in ['policy', 'principal', 'action', 'resource']",
    )?;
    let boundary_res = cozo.run_script(
        "?[policy_id, policy_label, relation, target_id, target_label, target_cat] := \
         *node{id: policy_id, label: policy_label, category: 'policy'}, \
         *edge{source: policy_id, target: target_id, relation: rel}, \
         *node{id: target_id, label: target_label, category: target_cat}, \
         target_cat in ['service', 'endpoint', 'config_key', 'deploy_surface', 'adr'], \
         relation = rel",
    )?;

    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut policy_actions: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    let mut policy_meta: BTreeMap<String, PolicyMeta> = BTreeMap::new();
    let mut auth_nodes = Vec::new();
    for row in &auth_res.rows {
        let (Some(id), Some(label), Some(cat)) = (
            row.first().and_then(datavalue_as_str),
            row.get(1).and_then(datavalue_as_str),
            row.get(2).and_then(datavalue_as_str),
        ) else {
            continue;
        };
        *counts.entry(cat.to_string()).or_insert(0) += 1;
        let meta = row.get(3).and_then(datavalue_json);
        let resolved = if cat == "policy" {
            let cedar_id = meta
                .as_ref()
                .and_then(|m| m.get("cedar_id"))
                .and_then(|v| v.as_str());
            let raw = meta
                .as_ref()
                .and_then(|m| m.get("raw"))
                .and_then(|v| v.as_str());
            let ann_id = meta.as_ref().and_then(annotations_id);
            crate::policy::cedar::policy_operator_label(label, cedar_id, ann_id, raw)
        } else {
            label.to_string()
        };
        if cat == "policy" {
            if let Some(action) = meta
                .as_ref()
                .and_then(|m| m.get("action"))
                .and_then(|v| v.as_str())
                .and_then(crate::policy::cedar::parse_cedar_action)
            {
                policy_actions.insert(id.to_string(), action);
            } else if let Some(action) = meta
                .as_ref()
                .and_then(|m| m.get("raw"))
                .and_then(|v| v.as_str())
                .and_then(crate::policy::cedar::parse_action_from_policy_raw)
            {
                policy_actions.insert(id.to_string(), action);
            }
            policy_meta.insert(
                id.to_string(),
                PolicyMeta {
                    source_file: meta
                        .as_ref()
                        .and_then(|m| m.get("source_file"))
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    effect: meta
                        .as_ref()
                        .and_then(|m| m.get("effect"))
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                },
            );
        }
        auth_nodes.push(serde_json::json!({
            "id": id,
            "label": resolved,
            "category": cat,
        }));
    }
    auth_nodes.sort_by(|a, b| {
        (
            a["category"].as_str().unwrap_or(""),
            a["label"].as_str().unwrap_or(""),
            a["id"].as_str().unwrap_or(""),
        )
            .cmp(&(
                b["category"].as_str().unwrap_or(""),
                b["label"].as_str().unwrap_or(""),
                b["id"].as_str().unwrap_or(""),
            ))
    });

    let mut links = Vec::new();
    for row in &boundary_res.rows {
        let (Some(pid), Some(plabel), Some(rel), Some(tid), Some(tlabel), Some(tcat)) = (
            row.first().and_then(datavalue_as_str),
            row.get(1).and_then(datavalue_as_str),
            row.get(2).and_then(datavalue_as_str),
            row.get(3).and_then(datavalue_as_str),
            row.get(4).and_then(datavalue_as_str),
            row.get(5).and_then(datavalue_as_str),
        ) else {
            continue;
        };
        let policy_label = auth_nodes
            .iter()
            .find(|n| n["id"].as_str() == Some(pid))
            .and_then(|n| n["label"].as_str())
            .unwrap_or(plabel)
            .to_string();
        links.push(crate::policy::cedar::BoundaryLink {
            policy_id: pid.to_string(),
            policy_label,
            relation: rel.to_string(),
            target_id: tid.to_string(),
            target_label: tlabel.to_string(),
            target_category: tcat.to_string(),
        });
    }
    let links = crate::policy::cedar::refine_boundary_links(links, &policy_actions);
    let boundary_edges: Vec<Value> = links
        .into_iter()
        .map(|l| {
            json!({
                "policy_id": l.policy_id,
                "policy_label": l.policy_label,
                "relation": l.relation,
                "target_id": l.target_id,
                "target_label": l.target_label,
                "target_category": l.target_category,
            })
        })
        .collect();

    Ok((counts, auth_nodes, boundary_edges, policy_meta))
}

fn relative_source_file(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() || s.contains('\\') {
        return None;
    }
    if s.starts_with('/') {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return None;
    }
    Some(s.to_string())
}

struct OperatorLinkRow {
    id: String,
    source_file: Option<String>,
    effect: Option<String>,
    relation: String,
    target_label: String,
    target_category: String,
    method: Option<String>,
    /// Indexed path. The sort key uses this value and never the public path.
    indexed_path: Option<String>,
    emitted_path: Option<String>,
    mounted_path: Option<String>,
    mount_prefix: Option<String>,
    mount_provenance: Option<String>,
    source_missing: bool,
    target_id: String,
}

impl OperatorLinkRow {
    fn sort_key(&self) -> (&str, &str, &str, &str, &str, &str, &str) {
        (
            self.id.as_str(),
            self.relation.as_str(),
            self.method.as_deref().unwrap_or(""),
            self.indexed_path.as_deref().unwrap_or(""),
            self.target_label.as_str(),
            self.target_category.as_str(),
            self.target_id.as_str(),
        )
    }

    fn into_json(self) -> Value {
        let mut item = Map::new();
        item.insert("id".to_string(), json!(self.id));
        if let Some(source_file) = self.source_file {
            item.insert("sourceFile".to_string(), json!(source_file));
        }
        if let Some(effect) = self.effect.filter(|s| !s.is_empty()) {
            item.insert("effect".to_string(), json!(effect));
        }
        item.insert("enforcement".to_string(), json!("none"));
        item.insert("linkKind".to_string(), json!("inferred"));
        item.insert("relation".to_string(), json!(self.relation));
        item.insert("targetLabel".to_string(), json!(self.target_label));
        item.insert("targetCategory".to_string(), json!(self.target_category));
        if let Some(method) = self.method {
            item.insert("method".to_string(), json!(method));
        }
        if let Some(path) = self.emitted_path {
            item.insert("path".to_string(), json!(path));
        }
        if let Some(path) = self.mounted_path {
            item.insert("mountedPath".to_string(), json!(path));
        }
        if let Some(prefix) = self.mount_prefix {
            item.insert("mountPrefix".to_string(), json!(prefix));
        }
        if let Some(provenance) = self.mount_provenance {
            item.insert("mountProvenance".to_string(), json!(provenance));
        }
        if self.source_missing {
            item.insert("sourceMissing".to_string(), json!(true));
        }
        Value::Object(item)
    }
}

struct LinkMountFields {
    method: Option<String>,
    indexed_path: Option<String>,
    emitted_path: Option<String>,
    mounted_path: Option<String>,
    mount_prefix: Option<String>,
    mount_provenance: Option<String>,
}

fn empty_link_mount() -> LinkMountFields {
    LinkMountFields {
        method: None,
        indexed_path: None,
        emitted_path: None,
        mounted_path: None,
        mount_prefix: None,
        mount_provenance: None,
    }
}

fn link_mount_fields(
    target_category: &str,
    target_id: &str,
    target_label: &str,
    mounts: &[crate::commands::endpoints::RouteMountRow],
) -> LinkMountFields {
    if target_category != "endpoint" {
        return empty_link_mount();
    }
    let Some((method, path)) =
        crate::policy::cedar::parse_endpoint_method_path(target_id, target_label)
    else {
        return empty_link_mount();
    };
    let evidence =
        crate::commands::endpoints::mount_evidence_for_stored_route(mounts, &method, &path);
    let (emitted_path, mounted_path, mount_prefix) =
        if evidence.provenance == "nest" || evidence.provenance == "literal" {
            let prefix = if evidence.provenance == "nest" {
                evidence.mount_prefix.clone()
            } else {
                None
            };
            (
                evidence.mounted_path.clone().or_else(|| Some(path.clone())),
                evidence.mounted_path.clone(),
                prefix,
            )
        } else {
            (Some(path.clone()), None, None)
        };
    LinkMountFields {
        method: Some(method),
        indexed_path: Some(path),
        emitted_path,
        mounted_path,
        mount_prefix,
        mount_provenance: Some(evidence.provenance.to_string()),
    }
}

fn security_boundary_links(
    edges: &[Value],
    policy_meta: &BTreeMap<String, PolicyMeta>,
    repo_root: &Utf8Path,
    mounts: &[crate::commands::endpoints::RouteMountRow],
) -> Vec<Value> {
    let mut rows: Vec<OperatorLinkRow> = edges
        .iter()
        .map(|edge| {
            let policy_id = edge["policy_id"].as_str().unwrap_or("");
            let id = edge["policy_label"].as_str().unwrap_or("").to_string();
            let meta = policy_meta.get(policy_id);
            let source_file = relative_source_file(meta.and_then(|m| m.source_file.as_deref()));
            let effect = meta.and_then(|m| m.effect.clone());
            let relation = edge["relation"].as_str().unwrap_or("").to_string();
            let target_label = edge["target_label"].as_str().unwrap_or("").to_string();
            let target_category = edge["target_category"].as_str().unwrap_or("").to_string();
            let target_id = edge["target_id"].as_str().unwrap_or("").to_string();
            let fields = link_mount_fields(&target_category, &target_id, &target_label, mounts);
            let source_missing = source_file
                .as_deref()
                .is_some_and(|rel| !repo_root.join(rel).exists());
            OperatorLinkRow {
                id,
                source_file,
                effect,
                relation,
                target_label,
                target_category,
                method: fields.method,
                indexed_path: fields.indexed_path,
                emitted_path: fields.emitted_path,
                mounted_path: fields.mounted_path,
                mount_prefix: fields.mount_prefix,
                mount_provenance: fields.mount_provenance,
                source_missing,
                target_id,
            }
        })
        .collect();
    rows.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
    rows.into_iter().map(OperatorLinkRow::into_json).collect()
}

fn boundary_target_cell(link: &Value) -> String {
    if let Some(mounted) = link.get("mountedPath").and_then(|value| value.as_str()) {
        let method = link
            .get("method")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        format!("{method} {mounted}")
    } else {
        link.get("targetLabel")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string()
    }
}

fn boundaries_cli_json(
    counts: &BTreeMap<String, usize>,
    auth_nodes: &[Value],
    boundary_edges: &[Value],
    operator_links: &[Value],
    coverage: &SecurityCoverage,
    empty: Option<(EmptyReason, String)>,
) -> Result<Value> {
    let freshness_status = if auth_nodes.is_empty() {
        "empty"
    } else {
        "available"
    };
    let mut map = Map::new();
    map.insert("schemaVersion".to_string(), json!(1u32));
    map.insert("kind".to_string(), json!("securityBoundaries"));
    map.insert("pdp".to_string(), json!(false));
    map.insert("authorization".to_string(), json!("declared"));
    map.insert("coverage".to_string(), coverage_json(coverage)?);
    map.insert(
        "freshness".to_string(),
        json!({ "status": freshness_status, "source": "cozoGraph" }),
    );
    map.insert("links".to_string(), json!(operator_links));
    map.insert("resultCount".to_string(), json!(operator_links.len()));
    map.insert("meta".to_string(), json!({ "counts": counts }));
    map.insert(
        "boundaries".to_string(),
        json!({
            "auth_nodes": auth_nodes,
            "boundary_edges": boundary_edges,
        }),
    );
    if let Some((reason, message)) = empty {
        map.insert("emptyReason".to_string(), json!(reason));
        map.insert("message".to_string(), json!(message));
    }
    Ok(Value::Object(map))
}

fn execute_boundaries(
    json: bool,
    verbose: bool,
    layout: &crate::state::layout::Layout,
) -> Result<()> {
    // Open the full StorageManager so we can reach both the CozoDB knowledge
    // graph (for the policy-node + graph-populated checks) and the SQLite
    // `api_routes` table (to count detected HTTP routes for the DX1 Cedar
    // template bootstrap offer).
    let storage = StorageManager::open_read_only(layout)?;
    let cozo = storage
        .cozo()
        .ok_or_else(|| miette::miette!("CozoDB not available"))?;

    let (counts, auth_nodes, boundary_edges, policy_meta) = assemble_security_boundaries(cozo)?;
    let mount_rows = crate::commands::endpoints::load_route_mount_rows(storage.get_connection())?;
    let operator_links =
        security_boundary_links(&boundary_edges, &policy_meta, &layout.root, &mount_rows);
    let note = crate::index::derived_rows::note(
        storage.get_connection(),
        &[
            crate::index::derived_rows::DerivedTable::ApiRoutes,
            crate::index::derived_rows::DerivedTable::DataModels,
        ],
    );

    if json {
        let empty = if auth_nodes.is_empty() {
            Some(if graph_has_any_nodes(cozo)? {
                (
                    EmptyReason::NoMatches,
                    "Knowledge graph is populated, but no Cedar policy/principal/action/resource nodes exist. \
                     This repo has no Cedar policy files configured — add them under 'policies/' and run \
                     `ledgerful index --analyze-graph` to populate this surface."
                        .to_string(),
                )
            } else {
                (
                    EmptyReason::NoIndexedData,
                    "Knowledge graph has not been built yet. Run `ledgerful index --analyze-graph` first, \
                     then add Cedar policy files to 'policies/' if this repo uses Cedar."
                        .to_string(),
                )
            })
        } else {
            None
        };
        let policies = complete_policy_count(cozo)?;
        let coverage = security_coverage(cozo, &boundary_edges, policies)?;
        let mut json_out = boundaries_cli_json(
            &counts,
            &auth_nodes,
            &boundary_edges,
            &operator_links,
            &coverage,
            empty,
        )?;
        if let Some(note) = &note {
            crate::output::empty::attach_index_note(&mut json_out, note);
        }
        crate::output::json::emit(&json_out)?;
    } else if auth_nodes.is_empty() {
        // CG-F35: empty taxonomy + DX1 prompt unchanged (no PDP one-liner).
        if graph_has_any_nodes(cozo)? {
            let routes = collect_detected_routes(storage.get_connection())?;
            if !routes.is_empty()
                && prompt_yes_no(&format!(
                    "No Cedar policy data found. Would you like to generate a template policy for your {} detected routes? [Y/n] ",
                    routes.len()
                ))
            {
                let written = write_cedar_template(&layout.root, &routes)?;
                let display_path = written
                    .strip_prefix(&layout.root)
                    .map(|p| p.to_string())
                    .unwrap_or_else(|_| written.to_string());
                println!(
                    "Generated {} permissive Cedar permit policies at {} {} edit to scope principal/resource, then run ledgerful index --analyze-graph.",
                    routes.len(),
                    display_path,
                    em_dash_with_style(resolve_table_style())
                );
            } else {
                println!(
                    "{}",
                    "Knowledge graph is populated, but no Cedar policy data was found."
                        .if_supports_color(Stream::Stdout, |s| s.yellow())
                );
                println!(
                    "  This repo has no Cedar policy files configured. Add them under 'policies/' \
                     and run {} to populate this surface.",
                    "ledgerful index --analyze-graph"
                        .if_supports_color(Stream::Stdout, |s| s.style(Style::new().cyan().bold()))
                );
            }
        } else {
            println!(
                "{}",
                format!(
                    "No security boundary data found {} the knowledge graph has not been built yet.",
                    em_dash_with_style(resolve_table_style())
                )
                    .if_supports_color(Stream::Stdout, |s| s.yellow())
            );
            println!(
                "  Run {} first, then add Cedar policy files to 'policies/' if this repo uses Cedar.",
                "ledgerful index --analyze-graph"
                    .if_supports_color(Stream::Stdout, |s| s.style(Style::new().cyan().bold()))
            );
        }
    } else {
        let summary = ["policy", "principal", "action", "resource"]
            .iter()
            .map(|k| format!("{} {}", counts.get(*k).copied().unwrap_or(0), k))
            .collect::<Vec<_>>()
            .join(" | ");
        println!(
            "{}",
            format!("Security Boundaries  [{summary}]")
                .if_supports_color(Stream::Stdout, |s| s.style(Style::new().bold().green()))
        );
        println!(
            "{}",
            format!(
                "not a live PDP {} daemon auth is Bearer (0090).",
                em_dash_with_style(resolve_table_style())
            )
            .if_supports_color(Stream::Stdout, |s| s.dimmed())
        );

        println!(
            "\n{} ({} total)",
            format!(
                "Cross-Surface Boundary Links (policy {} protected entity):",
                arrow_with_style(resolve_table_style())
            )
            .if_supports_color(Stream::Stdout, |s| s.bold()),
            operator_links
                .len()
                .to_string()
                .if_supports_color(Stream::Stdout, |s| s.bold()),
        );
        if operator_links.is_empty() {
            println!(
                "{}",
                "  No cross-surface links found. Run `ledgerful index --incremental` to refresh."
                    .if_supports_color(Stream::Stdout, |s| s.dimmed())
            );
        } else {
            let mut boundary_table = Table::new();
            boundary_table.set_header(vec![
                "Policy",
                "Source",
                "Relation",
                "Target",
                "Enforcement",
            ]);
            for link in &operator_links {
                let source = link["sourceFile"]
                    .as_str()
                    .map(|s| truncate(s, 32))
                    .unwrap_or_else(|| em_dash_with_style(resolve_table_style()).to_string());
                boundary_table.add_row(vec![
                    truncate(link["id"].as_str().unwrap_or_default(), 40),
                    source,
                    link["relation"].as_str().unwrap_or_default().to_string(),
                    truncate(&boundary_target_cell(link), 40),
                    "none".to_string(),
                ]);
            }
            println!("{}", boundary_table);
        }

        let policies = complete_policy_count(cozo)?;
        let coverage = security_coverage(cozo, &boundary_edges, policies)?;
        println!(
            "  Declared coverage: {} unique endpoint targets of {} cross-surface links; {} indexed endpoint nodes. Not all HTTP routes have a Cedar permit.",
            coverage.linked_endpoints,
            operator_links.len(),
            coverage.indexed_endpoints
        );

        if verbose {
            println!(
                "\n{} ({} total)",
                "Authorization Nodes (policy/principal/action/resource):"
                    .if_supports_color(Stream::Stdout, |s| s.bold()),
                auth_nodes
                    .len()
                    .to_string()
                    .if_supports_color(Stream::Stdout, |s| s.bold()),
            );
            let mut auth_table = Table::new();
            auth_table.set_header(vec!["Category", "Label", "ID"]);
            for node in &auth_nodes {
                auth_table.add_row(vec![
                    node["category"].as_str().unwrap_or_default().to_string(),
                    truncate(node["label"].as_str().unwrap_or_default(), 60),
                    truncate(node["id"].as_str().unwrap_or_default(), 80),
                ]);
            }
            println!("{}", auth_table);
        }
    }
    if !json && let Some(note) = &note {
        println!("  {note}");
    }

    Ok(())
}

/// URN table only when `--verbose` appears after `boundaries`. Clap same-id
/// skip copies a leading `-v` onto the local field; that must not dump URNs.
fn urn_table_from_argv(parsed_verbose: bool) -> bool {
    // CLI flag detection only (URN table vs tracing); not an auth check.
    // nosemgrep: rust.lang.security.args.args
    let args: Vec<String> = std::env::args().collect();
    urn_table_from_args(parsed_verbose, &args)
}

fn urn_table_from_args(parsed_verbose: bool, args: &[String]) -> bool {
    match args.iter().position(|a| a == "boundaries") {
        Some(idx) => args.iter().skip(idx + 1).any(|a| a == "--verbose"),
        None => parsed_verbose,
    }
}

pub fn execute_security(args: SecurityArgs) -> Result<()> {
    let layout = get_layout()?;

    match args.command {
        SecuritySubcommands::Impact {
            inventory,
            changed: _,
            json,
        } => execute_impact(!inventory, json, &layout),
        SecuritySubcommands::Boundaries { json, verbose } => {
            execute_boundaries(json, urn_table_from_argv(verbose), &layout)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        COVERAGE_LIMITATION, COVERAGE_PROBE_FAILED_LIMITATION, SecurityCoverage, coverage_json,
        impact_policy_item, impact_title, linked_endpoint_count, urn_table_from_args,
    };
    use clap::CommandFactory;
    use std::collections::BTreeMap;

    #[test]
    fn security_impact_clap_about_is_inventory() {
        let cmd = crate::cli::args::Cli::command();
        let security = cmd
            .get_subcommands()
            .find(|c| c.get_name() == "security")
            .expect("security subcommand");
        let impact = security
            .get_subcommands()
            .find(|c| c.get_name() == "impact")
            .expect("impact subcommand");
        let about = impact
            .get_about()
            .map(|s| s.to_string())
            .unwrap_or_default();
        assert_eq!(
            about,
            "Policies touched by the current diff. --inventory lists every indexed policy"
        );
        assert!(
            !about.contains("Show security impact of recent changes"),
            "old Impact about must be gone, got: {about}"
        );
    }

    #[test]
    fn security_impact_titles_never_say_analysis() {
        assert_eq!(impact_title(false), "Security Policy Inventory");
        assert_eq!(impact_title(true), "Security Policy Impact");
        assert!(!impact_title(false).contains("Analysis"));
        assert!(!impact_title(true).contains("Analysis"));
    }

    #[test]
    fn security_impact_declared_action_omitted_when_unparsable() {
        let item = impact_policy_item(
            "urn:ledgerful:policy:test",
            "Policy: permit 0",
            "permit(principal, action, resource);",
            "permit",
            "policies/unconstrained.cedar",
            false,
            (None, None),
        );
        assert!(
            item.get("declaredAction").is_none(),
            "unparsable raw must omit declaredAction, got: {item}"
        );
        assert_eq!(item["enforcement"], "none");
        assert_eq!(item["label"], "Policy: permit 0");
    }

    #[test]
    fn security_impact_declared_action_from_raw_only() {
        let item = impact_policy_item(
            "urn:ledgerful:policy:status",
            "Policy: permit 0",
            r#"@id("route_get_api_status")
permit (
    principal,
    action == Action::"GET /api/status",
    resource
);"#,
            "permit",
            "policies/daemon-api.cedar",
            false,
            (None, None),
        );
        assert_eq!(item["declaredAction"], "GET /api/status");
        assert_eq!(item["label"], "route_get_api_status");
        assert_eq!(item["id"], "urn:ledgerful:policy:status");
    }

    #[test]
    fn linked_endpoint_count_excludes_non_endpoint_protected_by() {
        let edges = vec![
            serde_json::json!({
                "relation": "protected_by",
                "target_category": "endpoint",
                "target_id": "urn:ledgerful:endpoint:GET:/status",
            }),
            serde_json::json!({
                "relation": "protected_by",
                "target_category": "endpoint",
                "target_id": "urn:ledgerful:endpoint:GET:/status",
            }),
            serde_json::json!({
                "relation": "protected_by",
                "target_category": "service",
                "target_id": "urn:ledgerful:service:daemon",
            }),
            serde_json::json!({
                "relation": "protected_by",
                "target_category": "deploy_surface",
                "target_id": "urn:ledgerful:deploy:local",
            }),
            serde_json::json!({
                "relation": "related_to",
                "target_category": "endpoint",
                "target_id": "urn:ledgerful:endpoint:GET:/other",
            }),
        ];
        assert_eq!(linked_endpoint_count(&edges), 1);
    }

    #[test]
    fn security_coverage_serde_is_camel_case() {
        let coverage = SecurityCoverage {
            policies: 8,
            linked_endpoints: 3,
            indexed_endpoints: 12,
            limitation: COVERAGE_LIMITATION.to_string(),
        };
        let v = coverage_json(&coverage).expect("serialize coverage");
        assert_eq!(v["policies"], 8);
        assert_eq!(v["linkedEndpoints"], 3);
        assert_eq!(v["indexedEndpoints"], 12);
        assert_eq!(v["limitation"], COVERAGE_LIMITATION);
        assert!(v.get("linked_endpoints").is_none());
        assert!(
            !COVERAGE_LIMITATION.contains("0186"),
            "limitation must stay repo-general"
        );
    }

    #[test]
    fn security_impact_label_uses_stored_cedar_id_when_raw_has_no_at_id() {
        let item = impact_policy_item(
            "urn:ledgerful:policy:status",
            "Policy: permit 6",
            "permit(principal, action, resource);",
            "permit",
            "policies/daemon-api.cedar",
            false,
            (Some("route_get_api_status"), None),
        );
        assert_eq!(item["label"], "route_get_api_status");
        assert_eq!(item["id"], "urn:ledgerful:policy:status");
        assert!(item.get("declaredAction").is_none());
    }

    #[test]
    fn security_impact_label_annotations_win_over_cedar_id() {
        let item = impact_policy_item(
            "urn:ledgerful:policy:status",
            "Policy: permit 6",
            "permit(principal, action, resource);",
            "permit",
            "policies/daemon-api.cedar",
            false,
            (Some("stale_auto_id"), Some("route_get_api_status")),
        );
        assert_eq!(item["label"], "route_get_api_status");
    }

    #[test]
    fn security_impact_label_empty_annotations_fall_through_to_cedar_id() {
        let item = impact_policy_item(
            "urn:ledgerful:policy:status",
            "Policy: permit 6",
            "permit(principal, action, resource);",
            "permit",
            "policies/daemon-api.cedar",
            false,
            (Some("route_get_api_hotspots"), Some("")),
        );
        assert_eq!(item["label"], "route_get_api_hotspots");
    }

    #[test]
    fn security_impact_label_raw_at_id_wins_over_cedar_id() {
        let item = impact_policy_item(
            "urn:ledgerful:policy:status",
            "Policy: permit 0",
            r#"@id("route_get_api_status")
permit (
    principal,
    action == Action::"GET /api/status",
    resource
);"#,
            "permit",
            "policies/daemon-api.cedar",
            false,
            (Some("stored_id"), None),
        );
        assert_eq!(item["label"], "route_get_api_status");
        assert_eq!(item["declaredAction"], "GET /api/status");
    }

    #[test]
    fn security_impact_coverage_degrades_when_probes_fail() {
        let cozo = crate::state::storage_cozo::CozoStorage::new_in_memory_bare()
            .expect("bare in-memory Cozo");
        let coverage = super::impact_coverage(&cozo, 8);
        assert_eq!(coverage.policies, 8);
        assert_eq!(coverage.linked_endpoints, 0);
        assert_eq!(coverage.indexed_endpoints, 0);
        assert_eq!(coverage.limitation, COVERAGE_PROBE_FAILED_LIMITATION);
        assert!(
            COVERAGE_PROBE_FAILED_LIMITATION.contains("unavailable"),
            "probe-fail limitation must name unavailability"
        );
        assert_ne!(COVERAGE_PROBE_FAILED_LIMITATION, COVERAGE_LIMITATION);
    }

    #[test]
    fn security_impact_execute_wires_label_chain_and_coverage() {
        let src = include_str!("security.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or(src);
        let start = prod
            .find("fn execute_impact(")
            .expect("execute_impact must exist");
        let after = &prod[start..];
        let next_fn = after[1..]
            .find("\nfn ")
            .map(|i| i + 1)
            .unwrap_or(after.len());
        let body = &after[..next_fn];
        assert!(
            body.contains("impact_coverage(cozo, indexed)"),
            "execute_impact must call impact_coverage: {body}"
        );
        assert!(
            body.contains("impact_policy_item("),
            "execute_impact must call impact_policy_item: {body}"
        );
        assert!(
            body.contains("cedar_id") && body.contains("annotations_id"),
            "execute_impact must pass extracted cedar_id and annotations_id"
        );
        assert!(
            !body.contains("None, None"),
            "execute_impact must not pass None, None into impact_policy_item"
        );
        assert!(
            !body.contains("assemble_security_boundaries"),
            "execute_impact must not assemble boundaries itself"
        );
        assert!(
            !body.contains("security_coverage("),
            "execute_impact must not call security_coverage directly"
        );
        assert!(
            body.contains("merge_member_mounts("),
            "execute_impact must call merge_member_mounts: {body}"
        );
        assert!(
            body.contains("parse_actions_from_policy_raw"),
            "execute_impact must parse every action member: {body}"
        );
    }

    #[test]
    fn security_coverage_cozo_err_is_hard() {
        let cozo = crate::state::storage_cozo::CozoStorage::new_in_memory_bare()
            .expect("bare in-memory Cozo");
        let err = super::endpoint_node_count(&cozo).expect_err("bare db has no node relation");
        assert!(
            !err.to_string().is_empty(),
            "probe failure must be a hard error"
        );
        assert!(
            super::complete_policy_count(&cozo).is_err(),
            "complete_policy_count must not silent-zero on probe failure"
        );
        assert!(
            super::security_coverage(&cozo, &[], 0).is_err(),
            "security_coverage must propagate Cozo probe Err"
        );
    }

    #[test]
    fn urn_table_only_when_verbose_follows_boundaries() {
        let after = ["ledgerful", "security", "boundaries", "--verbose"]
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        assert!(urn_table_from_args(true, &after));
        let leading_v = ["ledgerful", "-v", "security", "boundaries"]
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        assert!(
            !urn_table_from_args(true, &leading_v),
            "leading -v must not dump URNs"
        );
        let none = ["ledgerful", "security", "boundaries"]
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        assert!(!urn_table_from_args(false, &none));
        let lib_call: Vec<String> = vec!["integration".into()];
        assert!(
            urn_table_from_args(true, &lib_call),
            "library callers without argv `boundaries` keep the parsed flag"
        );
    }

    #[test]
    fn security_boundaries_relative_source_file_omits_absolute() {
        assert_eq!(
            super::relative_source_file(Some("policies/daemon-api.cedar")),
            Some("policies/daemon-api.cedar".to_string())
        );
        assert_eq!(
            super::relative_source_file(Some(r"C:\dev\ledgerful\policies\x.cedar")),
            None
        );
        assert_eq!(super::relative_source_file(Some("/abs/x.cedar")), None);
        assert_eq!(super::relative_source_file(Some(r"policies\x.cedar")), None);
        assert_eq!(super::relative_source_file(Some("")), None);
        assert_eq!(super::relative_source_file(None), None);
        assert_eq!(super::relative_source_file(Some("  ")), None);
    }

    #[test]
    fn security_boundaries_links_omit_source_missing_when_file_exists() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let policies = tmp.path().join("policies");
        std::fs::create_dir_all(&policies).expect("mkdir");
        std::fs::write(policies.join("daemon-api.cedar"), "permit();").expect("write");
        let root = camino::Utf8Path::from_path(tmp.path()).expect("utf8");
        let mut meta = BTreeMap::new();
        meta.insert(
            "urn:ledgerful:policy:p1".to_string(),
            super::PolicyMeta {
                source_file: Some("policies/daemon-api.cedar".to_string()),
                effect: Some("permit".to_string()),
            },
        );
        let edges = vec![serde_json::json!({
            "policy_id": "urn:ledgerful:policy:p1",
            "policy_label": "route_get_api_config",
            "relation": "protected_by",
            "target_id": "urn:ledgerful:endpoint:GET:/config",
            "target_label": "GET /config",
            "target_category": "endpoint",
        })];
        let links = super::security_boundary_links(&edges, &meta, root, &[]);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0]["id"], "route_get_api_config");
        assert_eq!(links[0]["sourceFile"], "policies/daemon-api.cedar");
        assert!(
            links[0].get("sourceMissing").is_none(),
            "existing file must omit sourceMissing: {}",
            links[0]
        );
        assert_eq!(links[0]["enforcement"], "none");
        assert_eq!(links[0]["linkKind"], "inferred");
        assert_eq!(links[0]["method"], "GET");
        assert_eq!(links[0]["path"], "/config");
        assert_eq!(links[0]["mountProvenance"], "unknown");
        assert!(links[0].get("mountedPath").is_none(), "{}", links[0]);
        assert!(
            !links[0]["id"].as_str().unwrap_or_default().contains("urn:"),
            "id must not be a URN"
        );
    }

    #[test]
    fn security_boundaries_links_source_missing_when_relative_absent() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = camino::Utf8Path::from_path(tmp.path()).expect("utf8");
        let mut meta = BTreeMap::new();
        meta.insert(
            "urn:ledgerful:policy:p1".to_string(),
            super::PolicyMeta {
                source_file: Some("policies/missing.cedar".to_string()),
                effect: Some("permit".to_string()),
            },
        );
        let edges = vec![serde_json::json!({
            "policy_id": "urn:ledgerful:policy:p1",
            "policy_label": "route_get_api_status",
            "relation": "protected_by",
            "target_id": "urn:ledgerful:endpoint:GET:/status",
            "target_label": "GET /status",
            "target_category": "endpoint",
        })];
        let links = super::security_boundary_links(&edges, &meta, root, &[]);
        assert_eq!(links[0]["sourceFile"], "policies/missing.cedar");
        assert_eq!(links[0]["sourceMissing"], true);
        assert_eq!(links[0]["mountProvenance"], "unknown");
        assert!(links[0].get("mountedPath").is_none(), "{}", links[0]);
    }

    #[test]
    fn security_boundaries_links_omit_absolute_source_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = camino::Utf8Path::from_path(tmp.path()).expect("utf8");
        let mut meta = BTreeMap::new();
        meta.insert(
            "urn:ledgerful:policy:p1".to_string(),
            super::PolicyMeta {
                source_file: Some(r"C:\dev\ledgerful\policies\x.cedar".to_string()),
                effect: Some("permit".to_string()),
            },
        );
        let edges = vec![serde_json::json!({
            "policy_id": "urn:ledgerful:policy:p1",
            "policy_label": "route_get_api_ledger",
            "relation": "protected_by",
            "target_id": "urn:ledgerful:endpoint:GET:/ledger",
            "target_label": "GET /ledger",
            "target_category": "endpoint",
        })];
        let links = super::security_boundary_links(&edges, &meta, root, &[]);
        assert!(links[0].get("sourceFile").is_none(), "{}", links[0]);
        assert!(links[0].get("sourceMissing").is_none(), "{}", links[0]);
        assert_eq!(links[0]["mountProvenance"], "unknown");
        assert!(links[0].get("mountedPath").is_none(), "{}", links[0]);
    }

    #[test]
    fn security_boundaries_unparseable_endpoint_omits_method_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = camino::Utf8Path::from_path(tmp.path()).expect("utf8");
        let meta = BTreeMap::new();
        let edges = vec![serde_json::json!({
            "policy_id": "urn:p",
            "policy_label": "route_odd",
            "relation": "protected_by",
            "target_id": "not-an-endpoint-urn",
            "target_label": "nopath",
            "target_category": "endpoint",
        })];
        let links = super::security_boundary_links(&edges, &meta, root, &[]);
        assert_eq!(links[0]["id"], "route_odd");
        assert!(links[0].get("method").is_none(), "{}", links[0]);
        assert!(links[0].get("path").is_none(), "{}", links[0]);
        assert!(links[0].get("mountedPath").is_none(), "{}", links[0]);
        assert!(links[0].get("mountPrefix").is_none(), "{}", links[0]);
        assert!(links[0].get("mountProvenance").is_none(), "{}", links[0]);
    }

    #[test]
    fn security_boundaries_links_sort_uses_target_id_tiebreak() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = camino::Utf8Path::from_path(tmp.path()).expect("utf8");
        let meta = BTreeMap::new();
        let edges = vec![
            serde_json::json!({
                "policy_id": "urn:b",
                "policy_label": "same",
                "relation": "protected_by",
                "target_id": "urn:ledgerful:endpoint:GET:/z",
                "target_label": "GET /dup",
                "target_category": "endpoint",
            }),
            serde_json::json!({
                "policy_id": "urn:a",
                "policy_label": "same",
                "relation": "protected_by",
                "target_id": "urn:ledgerful:endpoint:GET:/a",
                "target_label": "GET /dup",
                "target_category": "endpoint",
            }),
        ];
        let links = super::security_boundary_links(&edges, &meta, root, &[]);
        assert_eq!(links[0]["path"], "/a");
        assert_eq!(links[1]["path"], "/z");
        assert_eq!(links[0]["mountProvenance"], "unknown");
        assert_eq!(links[1]["mountProvenance"], "unknown");
    }

    #[test]
    fn security_boundaries_json_key_order_and_result_count() {
        let coverage = SecurityCoverage {
            policies: 8,
            linked_endpoints: 0,
            indexed_endpoints: 12,
            limitation: COVERAGE_LIMITATION.to_string(),
        };
        let counts = BTreeMap::from([("policy".to_string(), 8usize)]);
        let auth = vec![serde_json::json!({"id": "urn:p", "label": "p", "category": "policy"})];
        let v =
            super::boundaries_cli_json(&counts, &auth, &[], &[], &coverage, None).expect("json");
        let obj = v.as_object().expect("object");
        let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        assert_eq!(keys.first().copied(), Some("schemaVersion"));
        let links_i = keys.iter().position(|k| *k == "links").expect("links");
        let meta_i = keys.iter().position(|k| *k == "meta").expect("meta");
        assert!(links_i < meta_i, "links before meta: {keys:?}");
        assert_eq!(v["schemaVersion"], 1);
        assert_eq!(v["kind"], "securityBoundaries");
        assert_eq!(v["resultCount"], 0);
        assert_eq!(v["freshness"]["status"], "available");
        assert_eq!(v["freshness"]["source"], "cozoGraph");
        assert!(v.get("emptyReason").is_none());
    }

    #[test]
    fn security_impact_inventory_conflicts_with_changed() {
        let cmd = crate::cli::args::Cli::command();
        let err = cmd
            .try_get_matches_from([
                "ledgerful",
                "security",
                "impact",
                "--inventory",
                "--changed",
            ])
            .expect_err("both flags conflict");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    fn mount_row(
        method: &str,
        path: &str,
        framework: &str,
        prefix: Option<&str>,
        file_path: Option<&str>,
        handler_file: Option<&str>,
    ) -> crate::commands::endpoints::RouteMountRow {
        crate::commands::endpoints::RouteMountRow {
            method: method.to_string(),
            path_pattern: path.to_string(),
            framework: framework.to_string(),
            mount_prefix: prefix.map(str::to_string),
            file_path: file_path.map(str::to_string),
            handler_file: handler_file.map(str::to_string),
            route_source: "DECORATOR".to_string(),
        }
    }

    #[test]
    fn mount_evidence_unique_nest_joins_prefix() {
        let row = mount_row(
            "GET",
            "/config",
            "Axum",
            Some("/api"),
            Some("./src/router.rs"),
            Some("src/handler.rs"),
        );
        let mut fixture = mount_row(
            "GET",
            "/config",
            "Axum",
            Some("/other"),
            Some("src/fixture.rs"),
            None,
        );
        fixture.route_source = "TEST".to_string();
        let evidence = crate::commands::endpoints::mount_evidence_for_stored_route(
            &[row, fixture],
            "get",
            "/config",
        );
        assert_eq!(evidence.provenance, "nest");
        assert_eq!(evidence.mounted_path.as_deref(), Some("/api/config"));
        assert_eq!(evidence.mount_prefix.as_deref(), Some("/api"));
        assert_eq!(
            evidence.route_files,
            vec!["src/handler.rs".to_string(), "src/router.rs".to_string()]
        );

        let rejected = mount_row(
            "GET",
            "/config",
            "Axum",
            Some("/api"),
            Some("/abs/router.rs"),
            Some("C:/x.rs"),
        );
        let evidence = crate::commands::endpoints::mount_evidence_for_stored_route(
            std::slice::from_ref(&rejected),
            "GET",
            "/config",
        );
        assert_eq!(evidence.provenance, "nest");
        assert!(evidence.route_files.is_empty());
    }

    #[test]
    fn mount_evidence_unique_literal_axum_keeps_pattern() {
        let row = mount_row("GET", "/health", "Axum", None, None, None);
        let evidence = crate::commands::endpoints::mount_evidence_for_stored_route(
            std::slice::from_ref(&row),
            "GET",
            "/health",
        );
        assert_eq!(evidence.provenance, "literal");
        assert_eq!(evidence.mounted_path.as_deref(), Some("/health"));
        assert!(evidence.mount_prefix.is_none());
    }

    #[test]
    fn mount_evidence_unknown_framework_omits_mounted_path() {
        let row = mount_row("GET", "/health", "Actix", None, None, None);
        let evidence = crate::commands::endpoints::mount_evidence_for_stored_route(
            std::slice::from_ref(&row),
            "GET",
            "/health",
        );
        assert_eq!(evidence.provenance, "unknown");
        assert!(evidence.mounted_path.is_none());
        assert!(evidence.mount_prefix.is_none());
        assert!(evidence.route_files.is_empty());
    }

    #[test]
    fn mount_evidence_no_row_is_unknown() {
        let evidence =
            crate::commands::endpoints::mount_evidence_for_stored_route(&[], "GET", "/config");
        assert_eq!(evidence.provenance, "unknown");
        assert!(evidence.mounted_path.is_none());
    }

    #[test]
    fn mount_evidence_cedar_action_rejects_v1_prefix() {
        let row = mount_row("GET", "/config", "Axum", Some("/v1"), None, None);
        let evidence = crate::commands::endpoints::mount_evidence_for_cedar_action(
            std::slice::from_ref(&row),
            "GET",
            "/api/config",
        );
        assert_eq!(evidence.provenance, "unknown");
        assert!(evidence.mounted_path.is_none());
        assert!(evidence.mount_prefix.is_none());
    }

    #[test]
    fn mount_evidence_disagreeing_prefixes_are_ambiguous() {
        let rows = vec![
            mount_row(
                "GET",
                "/config",
                "Axum",
                Some("/api"),
                Some("src/a.rs"),
                None,
            ),
            mount_row(
                "GET",
                "/config",
                "Actix",
                Some("/internal"),
                Some("src/b.rs"),
                None,
            ),
        ];
        let evidence =
            crate::commands::endpoints::mount_evidence_for_stored_route(&rows, "GET", "/config");
        assert_eq!(evidence.provenance, "ambiguous");
        assert!(evidence.mounted_path.is_none());
        assert!(evidence.mount_prefix.is_none());
        assert_eq!(
            evidence.route_files,
            vec!["src/a.rs".to_string(), "src/b.rs".to_string()]
        );
    }

    #[test]
    fn mount_evidence_cedar_action_disagreeing_triples_are_ambiguous() {
        let rows = vec![
            mount_row("GET", "/api/config", "Axum", None, Some("src/lit.rs"), None),
            mount_row(
                "GET",
                "/config",
                "Axum",
                Some("/api"),
                Some("src/nest.rs"),
                None,
            ),
        ];
        let evidence = crate::commands::endpoints::mount_evidence_for_cedar_action(
            &rows,
            "GET",
            "/api/config",
        );
        assert_eq!(evidence.provenance, "ambiguous");
        assert!(evidence.mounted_path.is_none());
        assert!(evidence.mount_prefix.is_none());
        assert_eq!(
            evidence.route_files,
            vec!["src/lit.rs".to_string(), "src/nest.rs".to_string()]
        );
    }

    #[test]
    fn mount_evidence_cedar_action_unknown_actix_keeps_route_file() {
        let row = mount_row(
            "GET",
            "/health",
            "Actix",
            None,
            Some(r"src\health.rs"),
            None,
        );
        let evidence = crate::commands::endpoints::mount_evidence_for_cedar_action(
            std::slice::from_ref(&row),
            "GET",
            "/health",
        );
        assert_eq!(evidence.provenance, "unknown");
        assert!(evidence.mounted_path.is_none());
        assert!(evidence.mount_prefix.is_none());
        assert_eq!(evidence.route_files, vec!["src/health.rs".to_string()]);

        let diff = std::collections::HashSet::from(["src/health.rs".to_string()]);
        assert!(super::route_file_in_diff(&evidence.route_files, &diff));
    }

    #[test]
    fn mount_evidence_cedar_action_unknown_rejects_api_prefix_guess() {
        let row = mount_row("GET", "/users", "Actix", None, Some("src/users.rs"), None);
        let evidence = crate::commands::endpoints::mount_evidence_for_cedar_action(
            std::slice::from_ref(&row),
            "GET",
            "/api/users",
        );
        assert_eq!(evidence.provenance, "unknown");
        assert!(evidence.route_files.is_empty());
    }

    #[test]
    fn mount_evidence_test_rows_contribute_no_route_file() {
        let mut test_source =
            mount_row("GET", "/health", "Actix", None, Some("src/health.rs"), None);
        test_source.route_source = "TEST".to_string();
        let test_path = mount_row(
            "GET",
            "/health",
            "Actix",
            None,
            Some("tests/health.rs"),
            None,
        );
        let evidence = crate::commands::endpoints::mount_evidence_for_cedar_action(
            &[test_source, test_path],
            "GET",
            "/health",
        );
        assert_eq!(evidence.provenance, "unknown");
        assert!(evidence.route_files.is_empty());
    }

    #[test]
    fn mount_evidence_literal_and_unknown_overlap_is_ambiguous() {
        let rows = vec![
            mount_row(
                "GET",
                "/api/config",
                "Axum",
                None,
                Some("src/axum.rs"),
                None,
            ),
            mount_row(
                "GET",
                "/api/config",
                "Actix",
                None,
                Some("src/actix.rs"),
                None,
            ),
        ];
        let evidence = crate::commands::endpoints::mount_evidence_for_cedar_action(
            &rows,
            "GET",
            "/api/config",
        );
        assert_eq!(evidence.provenance, "ambiguous");
        assert!(evidence.mounted_path.is_none());
        assert!(evidence.mount_prefix.is_none());
        assert_eq!(
            evidence.route_files,
            vec!["src/actix.rs".to_string(), "src/axum.rs".to_string()]
        );
    }

    fn evidence_with(
        provenance: &'static str,
        mounted_path: Option<&str>,
        files: &[&str],
    ) -> crate::commands::endpoints::MountEvidence {
        crate::commands::endpoints::MountEvidence {
            provenance,
            mount_prefix: None,
            mounted_path: mounted_path.map(str::to_string),
            route_files: files.iter().map(|file| (*file).to_string()).collect(),
        }
    }

    #[test]
    fn merge_member_mounts_unions_files_and_collapses_disagreement() {
        let health = evidence_with("unknown", None, &[]);
        let orders = evidence_with("literal", Some("/api/orders"), &["src/orders.rs"]);
        let merged = super::merge_member_mounts(&[("/health", &health), ("/api/orders", &orders)]);
        assert_eq!(merged.provenance, "ambiguous");
        assert!(merged.mounted_path.is_none());
        assert_eq!(merged.route_files, vec!["src/orders.rs".to_string()]);

        let users = evidence_with("unknown", None, &[]);
        let admin = evidence_with("unknown", None, &[]);
        let merged = super::merge_member_mounts(&[("/api/users", &users), ("/api/admin", &admin)]);
        assert_eq!(merged.provenance, "ambiguous");
        assert!(merged.route_files.is_empty());

        let get_health = evidence_with("unknown", None, &["src/health_post.rs"]);
        let post_health = evidence_with("unknown", None, &["src/health_get.rs"]);
        let merged =
            super::merge_member_mounts(&[("/health", &get_health), ("/health", &post_health)]);
        assert_eq!(merged.provenance, "unknown");
        assert!(merged.mounted_path.is_none());
        assert_eq!(
            merged.route_files,
            vec![
                "src/health_get.rs".to_string(),
                "src/health_post.rs".to_string()
            ]
        );

        let get_users = evidence_with("literal", Some("/api/users"), &["src/users.rs"]);
        let post_users = evidence_with("literal", Some("/api/users"), &["src/users_post.rs"]);
        let merged =
            super::merge_member_mounts(&[("/api/users", &get_users), ("/api/users", &post_users)]);
        assert_eq!(merged.provenance, "literal");
        assert_eq!(merged.mounted_path.as_deref(), Some("/api/users"));
        assert_eq!(
            merged.route_files,
            vec!["src/users.rs".to_string(), "src/users_post.rs".to_string()]
        );

        let unknown_post = evidence_with("unknown", None, &[]);
        let merged = super::merge_member_mounts(&[
            ("/api/users", &get_users),
            ("/api/users", &unknown_post),
        ]);
        assert_eq!(merged.provenance, "ambiguous");
        assert!(merged.mounted_path.is_none());
        assert_eq!(merged.route_files, vec!["src/users.rs".to_string()]);
    }

    #[test]
    fn merge_member_mounts_linked_route_sets_change_evidence() {
        let raw = r#"permit (
    principal,
    action in [Action::"GET /health", Action::"POST /api/orders"],
    resource
);"#;
        let health = evidence_with("unknown", None, &[]);
        let orders = evidence_with("literal", Some("/api/orders"), &["src/orders.rs"]);
        let merged = super::merge_member_mounts(&[("/health", &health), ("/api/orders", &orders)]);
        let diff = std::collections::HashSet::from(["src/orders.rs".to_string()]);
        let route_member = super::route_file_in_diff(&merged.route_files, &diff);
        let policy_member = false;
        let is_changed = policy_member || route_member;
        let mut item = super::impact_policy_item(
            "urn:ledgerful:policy:list",
            "route_list",
            raw,
            "permit",
            "policies/list.cedar",
            is_changed,
            (None, None),
        );
        super::apply_impact_route_fields(&mut item, &merged, policy_member, route_member, false);
        assert_eq!(item["declaredAction"], "GET /health");
        assert_eq!(item["is_changed"], true);
        assert_eq!(item["changeEvidence"], "linkedRoute");
        assert_eq!(item["mountProvenance"], "ambiguous");
        assert!(item.get("mountedPath").is_none());
        assert!(item.get("mountPrefix").is_none());

        let health_file = evidence_with("unknown", None, &["src/health.rs"]);
        let merged =
            super::merge_member_mounts(&[("/health", &health_file), ("/api/orders", &orders)]);
        let route_member = super::route_file_in_diff(&merged.route_files, &diff);
        assert!(route_member);
        assert_eq!(
            super::change_evidence_token(false, route_member),
            Some("linkedRoute")
        );
    }

    #[test]
    fn security_impact_change_evidence_tokens() {
        let policy = "policies/daemon-api.cedar";
        let route = "src/router.rs";
        let policy_only = std::collections::HashSet::from([policy.to_string()]);
        assert!(super::policy_source_in_diff(policy, &policy_only));
        assert!(!super::route_file_in_diff(
            &[route.to_string()],
            &policy_only
        ));
        assert_eq!(
            super::change_evidence_token(true, false),
            Some("policyFile")
        );

        let route_only = std::collections::HashSet::from([route.to_string()]);
        assert!(!super::policy_source_in_diff(policy, &route_only));
        assert!(super::route_file_in_diff(&[route.to_string()], &route_only));
        assert_eq!(
            super::change_evidence_token(false, true),
            Some("linkedRoute")
        );

        assert_eq!(
            super::change_evidence_token(true, true),
            Some("policyFileAndLinkedRoute")
        );
        assert!(!super::route_file_in_diff(&[], &route_only));
        assert_eq!(super::change_evidence_token(false, false), None);

        let readme = std::collections::HashSet::from(["README.md".to_string()]);
        assert!(!super::policy_source_in_diff(policy, &readme));
        assert!(!super::route_file_in_diff(&[route.to_string()], &readme));
        assert!(!super::policy_source_in_diff(
            r"C:\policies\x.cedar",
            &policy_only
        ));
    }

    #[test]
    fn security_boundaries_target_cell_uses_mounted_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = camino::Utf8Path::from_path(tmp.path()).expect("utf8");
        let edges = vec![serde_json::json!({
            "policy_id": "urn:p",
            "policy_label": "route_get_api_config",
            "relation": "protected_by",
            "target_id": "urn:ledgerful:endpoint:GET:/config",
            "target_label": "GET /config",
            "target_category": "endpoint",
        })];
        let nest = vec![mount_row(
            "GET",
            "/config",
            "Axum",
            Some("/api"),
            None,
            None,
        )];
        let links = super::security_boundary_links(&edges, &BTreeMap::new(), root, &nest);
        assert_eq!(links[0]["mountedPath"], "/api/config");
        assert_eq!(super::boundary_target_cell(&links[0]), "GET /api/config");

        let ambiguous = vec![
            mount_row("GET", "/config", "Axum", Some("/api"), None, None),
            mount_row("GET", "/config", "Axum", Some("/internal"), None, None),
        ];
        let links = super::security_boundary_links(&edges, &BTreeMap::new(), root, &ambiguous);
        assert_eq!(links[0]["path"], "/config");
        assert_eq!(links[0]["mountProvenance"], "ambiguous");
        assert!(links[0].get("mountedPath").is_none(), "{}", links[0]);
        assert!(links[0].get("mountPrefix").is_none(), "{}", links[0]);
        assert_eq!(super::boundary_target_cell(&links[0]), "GET /config");

        let health_edges = vec![serde_json::json!({
            "policy_id": "urn:p",
            "policy_label": "route_get_health",
            "relation": "protected_by",
            "target_id": "urn:ledgerful:endpoint:GET:/health",
            "target_label": "GET /health",
            "target_category": "endpoint",
        })];
        let actix = vec![mount_row(
            "GET",
            "/health",
            "Actix",
            None,
            Some("src/health.rs"),
            None,
        )];
        let links = super::security_boundary_links(&health_edges, &BTreeMap::new(), root, &actix);
        assert_eq!(links[0]["path"], "/health");
        assert_eq!(links[0]["mountProvenance"], "unknown");
        assert!(links[0].get("mountedPath").is_none(), "{}", links[0]);
        assert!(links[0].get("mountPrefix").is_none(), "{}", links[0]);
    }

    #[test]
    fn security_boundaries_links_use_loaded_mount() {
        let conn = rusqlite::Connection::open_in_memory().expect("memory");
        let mut conn = conn;
        crate::state::migrations::get_migrations()
            .to_latest(&mut conn)
            .expect("migrate");
        let storage = crate::state::storage::StorageManager::init_from_conn(conn);
        let conn = storage.get_connection();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            (
                "src/router.rs",
                "Rust",
                "hash_link",
                20,
                "2026-05-01T00:00:00Z",
            ),
        )
        .expect("file");
        let file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO api_routes
                (method, path_pattern, handler_symbol_name, handler_file_id,
                 framework, route_source, mount_prefix, is_dynamic, route_confidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![
                "GET",
                "/config",
                "config_handler",
                file_id,
                "Axum",
                "DECORATOR",
                "/api",
                0,
                1.0,
                "2026-05-01T00:00:00Z",
            ],
        )
        .expect("route");
        let rows = crate::commands::endpoints::load_route_mount_rows(conn).expect("rows");
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = camino::Utf8Path::from_path(tmp.path()).expect("utf8");
        let edges = vec![serde_json::json!({
            "policy_id": "urn:p",
            "policy_label": "route_get_api_config",
            "relation": "protected_by",
            "target_id": "urn:ledgerful:endpoint:GET:/config",
            "target_label": "GET /config",
            "target_category": "endpoint",
        })];
        let links = super::security_boundary_links(&edges, &BTreeMap::new(), root, &rows);
        assert_eq!(links[0]["path"], "/api/config");
        assert_eq!(links[0]["mountedPath"], "/api/config");
        assert_eq!(links[0]["mountPrefix"], "/api");
        assert_eq!(links[0]["mountProvenance"], "nest");
    }
}
