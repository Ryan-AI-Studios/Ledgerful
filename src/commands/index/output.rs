use crate::index::ServiceIndexStats;
use miette::{IntoDiagnostic, Result};

/// Bundles all index statistics for output formatting.
/// Eliminates the 15-parameter signatures on print helpers.
pub(crate) struct IndexOutputStats {
    pub(crate) stats: crate::index::orchestrator::IndexStats,
    pub(crate) doc_stats: crate::index::docs::DocIndexStats,
    pub(crate) topo_stats: crate::index::topology::TopologyIndexStats,
    pub(crate) ep_stats: crate::index::entrypoint::EntrypointStats,
    pub(crate) service_stats: ServiceIndexStats,
    pub(crate) cg_stats: crate::index::call_graph::CallGraphStats,
    pub(crate) route_stats: crate::index::routes::RouteStats,
    pub(crate) dm_stats: crate::index::data_models::DataModelStats,
    pub(crate) obs_stats: crate::index::observability::ObservabilityStats,
    pub(crate) tm_stats: crate::index::test_mapping::TestMappingStats,
    pub(crate) ci_stats: crate::index::ci_gates::CIGateStats,
    pub(crate) env_stats: crate::index::env_schema::EnvSchemaStats,
    pub(crate) cent_stats: crate::index::centrality::CentralityStats,
    pub(crate) contracts_summary: Option<crate::contracts::index::ContractsIndexSummary>,
    pub(crate) analyze_graph: bool,
    /// 0733: steps that were skipped; their numbers are those of the last run.
    pub(crate) up_to_date_steps: &'static [&'static str],
    /// SCIP augment result (DoD-14: always present when set — never omit for "found nothing").
    pub(crate) scip: Option<crate::scip::ScipIndexJson>,
}

pub(crate) fn print_json_output(output: &IndexOutputStats) -> Result<()> {
    let mut merged = serde_json::to_value(&output.stats).into_diagnostic()?;
    let doc_obj = serde_json::to_value(&output.doc_stats).into_diagnostic()?;
    let topo_obj = serde_json::to_value(&output.topo_stats).into_diagnostic()?;
    let ep_obj = serde_json::to_value(&output.ep_stats).into_diagnostic()?;
    let service_obj = serde_json::to_value(&output.service_stats).into_diagnostic()?;
    if let (Some(map), Some(doc)) = (merged.as_object_mut(), doc_obj.as_object()) {
        for (k, v) in doc {
            map.insert(format!("doc_{}", k), v.clone());
        }
    }
    if let (Some(map), Some(topo)) = (merged.as_object_mut(), topo_obj.as_object()) {
        for (k, v) in topo {
            map.insert(format!("topo_{}", k), v.clone());
        }
    }
    if let (Some(map), Some(ep)) = (merged.as_object_mut(), ep_obj.as_object()) {
        for (k, v) in ep {
            map.insert(format!("ep_{}", k), v.clone());
        }
    }
    if let (Some(map), Some(svc)) = (merged.as_object_mut(), service_obj.as_object()) {
        for (k, v) in svc {
            map.insert(format!("service_{}", k), v.clone());
        }
    }
    // cg_* counters are **native call-graph only** (built before SCIP augment).
    // SCIP edge deltas live under the top-level `scip` object (additive).
    let cg_obj = serde_json::to_value(&output.cg_stats).into_diagnostic()?;
    if let (Some(map), Some(cg)) = (merged.as_object_mut(), cg_obj.as_object()) {
        for (k, v) in cg {
            map.insert(format!("cg_{}", k), v.clone());
        }
    }
    let route_obj = serde_json::to_value(&output.route_stats).into_diagnostic()?;
    if let (Some(map), Some(route)) = (merged.as_object_mut(), route_obj.as_object()) {
        for (k, v) in route {
            map.insert(format!("route_{}", k), v.clone());
        }
    }
    let dm_obj = serde_json::to_value(&output.dm_stats).into_diagnostic()?;
    if let (Some(map), Some(dm)) = (merged.as_object_mut(), dm_obj.as_object()) {
        for (k, v) in dm {
            map.insert(format!("dm_{}", k), v.clone());
        }
    }
    let obs_obj = serde_json::to_value(&output.obs_stats).into_diagnostic()?;
    if let (Some(map), Some(obs)) = (merged.as_object_mut(), obs_obj.as_object()) {
        for (k, v) in obs {
            map.insert(format!("obs_{}", k), v.clone());
        }
    }
    let tm_obj = serde_json::to_value(&output.tm_stats).into_diagnostic()?;
    if let (Some(map), Some(tm)) = (merged.as_object_mut(), tm_obj.as_object()) {
        for (k, v) in tm {
            map.insert(format!("tm_{}", k), v.clone());
        }
    }
    let ci_obj = serde_json::to_value(&output.ci_stats).into_diagnostic()?;
    if let (Some(map), Some(ci)) = (merged.as_object_mut(), ci_obj.as_object()) {
        for (k, v) in ci {
            map.insert(format!("ci_{}", k), v.clone());
        }
    }
    let env_obj = serde_json::to_value(&output.env_stats).into_diagnostic()?;
    if let (Some(map), Some(env)) = (merged.as_object_mut(), env_obj.as_object()) {
        for (k, v) in env {
            map.insert(format!("env_{}", k), v.clone());
        }
    }
    if output.analyze_graph {
        let cent_obj = serde_json::to_value(&output.cent_stats).into_diagnostic()?;
        if let (Some(map), Some(cent)) = (merged.as_object_mut(), cent_obj.as_object()) {
            for (k, v) in cent {
                map.insert(format!("cent_{}", k), v.clone());
            }
        }
    }
    if let Some(ref cs) = output.contracts_summary {
        let cs_obj = serde_json::to_value(cs).into_diagnostic()?;
        if let (Some(map), Some(cs)) = (merged.as_object_mut(), cs_obj.as_object()) {
            for (k, v) in cs {
                map.insert(format!("contracts_{}", k), v.clone());
            }
        }
    }
    // SCIP section: always emit when present, including explicit did_not_run / failed
    // so agents never confuse "did not run" with "found nothing" (DoD-14).
    let scip_payload = output
        .scip
        .clone()
        .unwrap_or_else(crate::scip::ScipIndexJson::did_not_run);
    let scip_obj = serde_json::to_value(&scip_payload).into_diagnostic()?;
    if let Some(map) = merged.as_object_mut() {
        map.insert("scip".to_string(), scip_obj);
        map.insert(
            "up_to_date_steps".to_string(),
            serde_json::to_value(output.up_to_date_steps).into_diagnostic()?,
        );
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&merged).into_diagnostic()?
    );
    Ok(())
}

pub(crate) fn print_human_output(output: &IndexOutputStats) {
    println!("Indexing complete:");
    println!("  Files indexed:   {}", output.stats.files_indexed);
    println!("  Symbols indexed: {}", output.stats.symbols_indexed);
    if output.stats.parse_failures > 0 {
        println!("  Parse failures:  {}", output.stats.parse_failures);
    }
    if output.stats.skipped_binary > 0 {
        println!("  Skipped binary:  {}", output.stats.skipped_binary);
    }
    if output.stats.skipped_unsupported > 0 {
        println!(
            "  Skipped unsupported: {}",
            output.stats.skipped_unsupported
        );
    }
    println!("  Duration:        {}ms", output.stats.duration_ms);
    if !output.up_to_date_steps.is_empty() {
        println!(
            "  Up to date, not built again: entry points, call graph, routes, data models, \
             observability"
        );
    }
    println!();
    println!("Documentation:");
    println!("  Docs indexed:    {}", output.doc_stats.docs_indexed);
    if output.doc_stats.parse_failures > 0 {
        println!("  Doc parse failures: {}", output.doc_stats.parse_failures);
    }
    if output.doc_stats.missing_readme {
        println!("  README:          not found");
    } else {
        println!("  README:          found");
    }
    println!();
    println!("Topology:");
    println!(
        "  Directories classified: {}",
        output.topo_stats.directories_classified
    );
    if output.topo_stats.unclassified > 0 {
        println!("  Unclassified:    {}", output.topo_stats.unclassified);
    }
    let role_order = [
        crate::index::topology::DirectoryRole::Source,
        crate::index::topology::DirectoryRole::Test,
        crate::index::topology::DirectoryRole::Config,
        crate::index::topology::DirectoryRole::Infrastructure,
        crate::index::topology::DirectoryRole::Documentation,
        crate::index::topology::DirectoryRole::Generated,
        crate::index::topology::DirectoryRole::Vendor,
        crate::index::topology::DirectoryRole::BuildArtifact,
    ];
    for role in &role_order {
        if let Some(count) = output.topo_stats.role_counts.get(role) {
            println!("  {}: {}", role.as_str(), count);
        }
    }
    println!();
    println!("Entrypoints:");
    println!("  Entrypoints:   {}", output.ep_stats.entrypoints);
    println!("  Handlers:      {}", output.ep_stats.handlers);
    println!("  Public APIs:   {}", output.ep_stats.public_apis);
    println!("  Tests:         {}", output.ep_stats.tests);
    println!("  Internal:     {}", output.ep_stats.internal);
    println!();
    println!("Call Graph:");
    println!("  Edges:          {}", output.cg_stats.total_edges);
    println!("  Resolved:       {}", output.cg_stats.resolved_edges);
    println!("  Unresolved:     {}", output.cg_stats.unresolved_edges);
    println!("  Ambiguous:      {}", output.cg_stats.ambiguous_edges);
    println!("  Files processed: {}", output.cg_stats.files_processed);
    println!();
    // SCIP augment status (DoD-14: distinguish did-not-run from found-nothing)
    let scip = output
        .scip
        .as_ref()
        .cloned()
        .unwrap_or_else(crate::scip::ScipIndexJson::did_not_run);
    for line in format_scip_human_lines(&scip) {
        println!("{line}");
    }
    println!();
    println!("API Routes:");
    println!("  Total routes:   {}", output.route_stats.total_routes);
    if !output.route_stats.frameworks_detected.is_empty() {
        println!(
            "  Frameworks:    {}",
            output.route_stats.frameworks_detected.join(", ")
        );
    }
    println!("  Files processed: {}", output.route_stats.files_processed);
    println!();
    println!("Data Models:");
    println!("  Total models:   {}", output.dm_stats.total_models);
    println!("  Files processed: {}", output.dm_stats.files_processed);
    println!();
    println!("Observability:");
    println!("  Total patterns: {}", output.obs_stats.total_patterns);
    println!(
        "  Error handling patterns: {}",
        output.obs_stats.error_handling_patterns
    );
    println!(
        "  Telemetry patterns: {}",
        output.obs_stats.telemetry_patterns
    );
    println!("  Files processed: {}", output.obs_stats.files_processed);
    if output.obs_stats.files_skipped > 0 {
        println!("  Files skipped: {}", output.obs_stats.files_skipped);
    }
    println!();
    println!("Test Mapping:");
    println!("  Total mappings: {}", output.tm_stats.total_mappings);
    println!("  Import mappings: {}", output.tm_stats.import_mappings);
    println!(
        "  Naming convention mappings: {}",
        output.tm_stats.naming_convention_mappings
    );
    println!(
        "  Same-file mappings: {}",
        output.tm_stats.same_file_mappings
    );
    println!("  Files processed: {}", output.tm_stats.files_processed);
    println!();
    println!("CI/CD Gates:");
    println!("  Total gates: {}", output.ci_stats.total_gates);
    println!("  GitHub Actions: {}", output.ci_stats.github_actions_gates);
    println!("  GitLab CI: {}", output.ci_stats.gitlab_ci_gates);
    println!("  CircleCI: {}", output.ci_stats.circleci_gates);
    println!("  Makefile: {}", output.ci_stats.makefile_gates);
    println!("  Files processed: {}", output.ci_stats.files_processed);
    println!();
    println!("Env Schema:");
    println!(
        "  Total declarations: {}",
        output.env_stats.total_declarations
    );
    println!("  Total references: {}", output.env_stats.total_references);
    println!(
        "  Dotenv declarations: {}",
        output.env_stats.dotenv_declarations
    );
    println!(
        "  Config declarations: {}",
        output.env_stats.config_declarations
    );
    println!("  Files processed: {}", output.env_stats.files_processed);
    if output.env_stats.files_skipped > 0 {
        println!("  Files skipped: {}", output.env_stats.files_skipped);
    }
    if output.analyze_graph {
        println!();
        println!("Centrality:");
        println!("  Entry points:   {}", output.cent_stats.entry_points_count);
        println!("  Symbols computed: {}", output.cent_stats.symbols_computed);
        println!(
            "  Max entry points reaching one symbol: {}",
            output.cent_stats.max_reachable
        );
    }

    if let Some(ref cs) = output.contracts_summary {
        println!();
        println!("Contracts:");
        println!("  Specs parsed:     {}", cs.specs_parsed);
        println!("  New endpoints:    {}", cs.endpoints_new);
        println!("  Skipped:          {}", cs.endpoints_skipped);
        println!("  Deleted:          {}", cs.endpoints_deleted);
    }

    println!();
    println!("Services:");
    println!(
        "  Services inferred: {}",
        output.service_stats.services_inferred
    );
    println!(
        "  Files assigned:    {}",
        output.service_stats.files_assigned
    );
}

/// Pure SCIP human lines for `print_human_output` (DoD-5 unit-testable).
pub(crate) fn format_scip_human_lines(scip: &crate::scip::ScipIndexJson) -> Vec<String> {
    let mut lines = vec!["SCIP augment:".to_string()];
    if let Some(selection) = &scip.selection {
        use crate::scip::orchestrator::SelectionMode;
        let mode = match selection.mode {
            SelectionMode::Imported => "imported",
            SelectionMode::Automatic => "automatic (root-marker attempt)",
        };
        lines.push(format!("  Selection:      {mode}"));
        lines.push(format!(
            "  Selected:       {}",
            selection.selected_toolchain.unwrap_or("none")
        ));
        for row in &selection.rows {
            lines.push(format!(
                "  {}: {} [{}]",
                row.toolchain,
                row.status.as_str(),
                row.root_markers.join(", ")
            ));
        }
    }
    match scip.status {
        crate::scip::ScipRunStatus::DidNotRun => {
            lines.push("  Status:         did not run".to_string());
        }
        crate::scip::ScipRunStatus::Failed => {
            lines.push(format!(
                "  Status:         failed ({})",
                scip.message.as_deref().unwrap_or("unknown")
            ));
        }
        crate::scip::ScipRunStatus::Unavailable => {
            lines.push(format!(
                "  Status:         unavailable ({})",
                scip.message.as_deref().unwrap_or("no capable SCIP indexer")
            ));
        }
        crate::scip::ScipRunStatus::SkippedStale => {
            lines.push("  Status:         skipped (index hash unchanged)".to_string());
        }
        crate::scip::ScipRunStatus::Success => {
            lines.push("  Status:         success".to_string());
            if let Some(n) = scip.edges_added {
                lines.push(format!("  Edges added:    {n}"));
            }
            if let Some(n) = scip.edges_updated {
                lines.push(format!("  Edges updated:  {n}"));
            }
            if let Some(n) = scip.definitions_mapped {
                lines.push(format!("  Defs mapped:    {n}"));
            }
            if let Some(n) = scip.definitions_seen
                && n > 0
            {
                lines.push(format!("  Defs seen:      {n}"));
            }
            if let Some(n) = scip.references_seen {
                lines.push(format!("  Refs seen:      {n}"));
            }
            if let Some(n) = scip.edges_skipped_enclosing_disagreement
                && n > 0
            {
                lines.push(format!("  Skip disagree:  {n}"));
            }
            if let Some(n) = scip.edges_recovered_nest_prefer
                && n > 0
            {
                lines.push(format!("  Nest recovered: {n}"));
            }
            if let Some(n) = scip.edges_skipped_unmapped
                && n > 0
            {
                lines.push(format!("  Skip unmapped:  {n}"));
            }
            if let Some(n) = scip.edges_skipped_invalid_occ_range
                && n > 0
            {
                lines.push(format!("  Skip inv. range: {n}"));
            }
            if let Some(n) = scip.edges_skipped_duplicate
                && n > 0
            {
                lines.push(format!("  Skip duplicate: {n}"));
            }
            if let Some(n) = scip.definitions_skipped_invalid_range
                && n > 0
            {
                lines.push(format!("  Defs inv. range: {n}"));
            }
            if let Some(n) = scip.invalid_enclosing_fallback
                && n > 0
            {
                lines.push(format!("  Enc. fallback:  {n}"));
            }
            if let Some(n) = scip.files_skipped
                && n > 0
            {
                lines.push(format!("  Files skipped:  {n}"));
            }
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::format_scip_human_lines;
    use crate::scip::{ScipEdgeStats, ScipIndexJson, ScipRunStatus};

    #[test]
    fn scip_human_success_shows_skip_and_refs_labels() {
        let stats = ScipEdgeStats {
            edges_added: 2,
            edges_updated: 1,
            definitions_mapped: 4,
            definitions_seen: 5,
            files_skipped: 0,
            edges_skipped_enclosing_disagreement: 3,
            edges_recovered_nest_prefer: 4,
            edges_skipped_unmapped: 7,
            edges_skipped_invalid_occ_range: 0,
            edges_skipped_duplicate: 0,
            definitions_skipped_invalid_range: 0,
            invalid_enclosing_fallback: 0,
            references_seen: 20,
            ..Default::default()
        };
        let scip = ScipIndexJson::from_stats(&stats);
        assert!(matches!(scip.status, ScipRunStatus::Success));

        let text = format_scip_human_lines(&scip).join("\n");
        assert!(
            text.contains("Skip disagree"),
            "expected Skip disagree label; got:\n{text}"
        );
        assert!(
            text.contains("Nest recovered"),
            "expected Nest recovered label; got:\n{text}"
        );
        assert!(
            text.contains("Refs seen"),
            "expected Refs seen label; got:\n{text}"
        );
        assert!(
            text.contains("Skip unmapped"),
            "expected Skip unmapped label; got:\n{text}"
        );
        assert!(
            text.contains("Status:         success"),
            "expected success status; got:\n{text}"
        );
        // Non-zero skip values must appear
        assert!(text.contains("3"), "disagree count missing:\n{text}");
        assert!(text.contains("4"), "nest recovered count missing:\n{text}");
        assert!(text.contains("7"), "unmapped count missing:\n{text}");
        assert!(text.contains("20"), "refs_seen count missing:\n{text}");
    }

    #[test]
    fn scip_human_success_omits_zero_skip_labels() {
        let stats = ScipEdgeStats {
            edges_added: 1,
            references_seen: 1,
            edges_skipped_enclosing_disagreement: 0,
            edges_recovered_nest_prefer: 0,
            edges_skipped_unmapped: 0,
            ..Default::default()
        };
        let scip = ScipIndexJson::from_stats(&stats);
        let text = format_scip_human_lines(&scip).join("\n");
        assert!(
            !text.contains("Skip disagree"),
            "zero disagree must not print label; got:\n{text}"
        );
        assert!(
            !text.contains("Nest recovered"),
            "zero nest recovered must not print label; got:\n{text}"
        );
        assert!(
            !text.contains("Skip unmapped"),
            "zero unmapped must not print label; got:\n{text}"
        );
        assert!(
            text.contains("Refs seen"),
            "refs_seen always printed on success; got:\n{text}"
        );
    }

    #[test]
    fn scip_human_did_not_run() {
        let scip = ScipIndexJson::did_not_run();
        let text = format_scip_human_lines(&scip).join("\n");
        assert!(text.contains("did not run"), "got:\n{text}");
        assert!(!text.contains("Skip disagree"), "got:\n{text}");
    }

    #[test]
    fn scip_human_unavailable() {
        let scip = ScipIndexJson::unavailable("no capable SCIP indexer");
        assert!(matches!(scip.status, ScipRunStatus::Unavailable));
        let text = format_scip_human_lines(&scip).join("\n");
        assert!(
            text.contains("unavailable"),
            "expected unavailable status; got:\n{text}"
        );
        assert!(
            text.contains("no capable SCIP indexer"),
            "expected message; got:\n{text}"
        );
        assert!(
            !text.contains("failed"),
            "must not look like failed:\n{text}"
        );
        assert!(!text.contains("Skip disagree"), "got:\n{text}");
    }
}
