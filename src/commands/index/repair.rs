use super::repair_publish::{PublishOptions, open_no_write_reader, run_repair_pipeline};
use crate::config::model::Config;
use crate::index::staleness::{
    EmptyIndexReason, FreshnessSource, IndexFreshnessAssessment, IndexFreshnessState,
    assess_index_freshness, is_non_interactive,
};
use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use miette::{IntoDiagnostic, Result, miette};
use serde::Serialize;
use std::path::Path;

/// Confirmation text (decision D7, verbatim). Printed before a `--yes` or
/// non-interactive human run so the promise is visible either way.
pub(crate) const REPAIR_CONFIRM_PROMPT: &str = "Rebuild the repository index and save a verified backup of the current database? Ledger entries, history, and baselines will be preserved.";

const PREVIEW_KIND: &str = "indexRepairPreview";
const PROPOSED_FORCE_FULL_INDEX: &str = "force full index";
const PROPOSED_REPLACE_METADATA: &str = "replace metadata if successful";

/// Age-only camelCase assessment for `--repair-metadata --dry-run --json`.
/// Omits `emptyDiagnostics` (age-only assess always sets it `None`).
/// `staleFiles` / `unindexedFiles` are age-only zeros, not a content-drift verdict.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct IndexRepairAssessmentJson {
    state: IndexFreshnessState,
    #[serde(skip_serializing_if = "Option::is_none")]
    empty_reason: Option<EmptyIndexReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_indexed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    days_since_indexed: Option<u64>,
    indexed_files: usize,
    stale_files: usize,
    unindexed_files: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    sample_paths: Vec<String>,
    source: FreshnessSource,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct IndexRepairPreviewJson {
    schema_version: u32,
    kind: &'static str,
    executed: bool,
    dry_run: bool,
    assessment: IndexRepairAssessmentJson,
    proposed: Vec<String>,
}

impl From<&IndexFreshnessAssessment> for IndexRepairAssessmentJson {
    fn from(a: &IndexFreshnessAssessment) -> Self {
        Self {
            state: a.state.clone(),
            empty_reason: a.empty_reason.clone(),
            last_indexed_at: a.last_indexed_at.clone(),
            days_since_indexed: a.days_since_indexed,
            indexed_files: a.indexed_files,
            stale_files: a.stale_files,
            unindexed_files: a.unindexed_files,
            sample_paths: a.sample_paths.clone(),
            source: a.source.clone(),
            warnings: a.warnings.clone(),
        }
    }
}

fn locked_proposed() -> Vec<String> {
    let mut proposed = vec![
        PROPOSED_FORCE_FULL_INDEX.to_string(),
        PROPOSED_REPLACE_METADATA.to_string(),
    ];
    proposed.sort();
    proposed
}

fn repair_preview_json(assessment: &IndexFreshnessAssessment) -> IndexRepairPreviewJson {
    IndexRepairPreviewJson {
        schema_version: 1,
        kind: PREVIEW_KIND,
        executed: false,
        dry_run: true,
        assessment: IndexRepairAssessmentJson::from(assessment),
        proposed: locked_proposed(),
    }
}

/// What the repair rebuilds, clears, and preserves, with the command that
/// restores each cleared surface (human executed path only).
pub(crate) fn repair_scope_notice() -> String {
    [
        "Rebuilt now: project files, symbols, file bindings, index metadata.",
        "Cleared until restored (use the incremental commands below: a full `ledgerful index` currently fails while CI history exists):",
        "  - docs, topology, call edges, routes, data models, observability patterns, test mapping, CI gates, env, centrality (cleared) and the knowledge graph (not rebuilt; it still reflects the index before the repair): run `ledgerful index --incremental --analyze-graph`",
        "  - SCIP records: run `ledgerful index --incremental --auto-scip` or `ledgerful index --incremental --scip <PATH>`",
        "Preserved: ledger transactions and entries, signatures and chain head, snapshots, verification history, baselines, change evidence, config and registration, usage and timing data, embeddings, doc chunks, contract endpoints, deploy manifests, CI history and the file records it references.",
    ]
    .join("
")
}

/// Flags of one `index --repair-metadata` invocation.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RepairRequest {
    pub dry_run: bool,
    pub yes: bool,
    pub json: bool,
}

/// Isolated CLI entry: resolves layout and config (both read-only) and runs
/// the repair without any startup migration, telemetry, or write-mode open.
pub(crate) fn run_repair_metadata(request: RepairRequest) -> Result<()> {
    let layout = crate::commands::helpers::get_layout()?;
    let config = crate::config::load::load_config(&layout).unwrap_or_else(|err| {
        tracing::warn!("Failed to load config: {err}. Using defaults.");
        Config::default()
    });
    run_repair_metadata_in(&layout, &config, request)
}

/// Repair against an already resolved layout (library callers, tests).
pub(crate) fn run_repair_metadata_in(
    layout: &Layout,
    config: &Config,
    request: RepairRequest,
) -> Result<()> {
    run_repair_with_options(layout, config, request, &PublishOptions::default())
}

fn missing_db_error(db: &camino::Utf8Path) -> miette::Report {
    miette!(
        "No Ledgerful database at {db}; nothing to repair. Run `ledgerful index` to create the index."
    )
}

/// Exact schema check: older and newer databases both refuse, no prompt.
fn check_schema_version(conn: &rusqlite::Connection) -> Result<()> {
    let found: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| miette!("Could not read the database schema version: {e}"))?;
    let expected = crate::state::migrations::get_migrations_count();
    let expected_i64 = i64::try_from(expected).into_diagnostic()?;
    if found < expected_i64 {
        return Err(miette!(
            "Database schema v{found} is older than this binary (v{expected}). Run `ledgerful update --migrate`, then retry."
        ));
    }
    if found > expected_i64 {
        return Err(miette!(
            "Database schema v{found} is newer than this binary (v{expected}); upgrade ledgerful."
        ));
    }
    Ok(())
}

/// Open the live database for the preview and the refusal checks without
/// writing anything (see [`open_no_write_reader`]).
fn open_preview_reader(db: &Path) -> Result<rusqlite::Connection> {
    open_no_write_reader(db, std::time::Duration::from_millis(5000)).map(|reader| reader.conn)
}

fn run_repair_with_options(
    layout: &Layout,
    config: &Config,
    request: RepairRequest,
    opts: &PublishOptions,
) -> Result<()> {
    let RepairRequest { dry_run, yes, json } = request;
    let db_path = layout.state_subdir().join("ledger.db");
    if !db_path.as_std_path().is_file() {
        return Err(missing_db_error(&db_path));
    }

    // No-write, SQLite-only assessment; dropped before any write.
    let assessment = {
        let conn = open_preview_reader(db_path.as_std_path())?;
        check_schema_version(&conn)?;
        let storage = StorageManager::from_read_only_connection(conn, layout);
        assess_index_freshness(&storage, config.index.stale_threshold_days)
    };

    if json && dry_run {
        let preview = repair_preview_json(&assessment);
        println!(
            "{}",
            serde_json::to_string_pretty(&preview).into_diagnostic()?
        );
        return Ok(());
    }

    if !json {
        println!("Current metadata state: {:?}", assessment.state);
    }

    if dry_run {
        if !json {
            println!("Dry run mode. Would force full index and replace metadata if successful.");
        }
        return Ok(());
    }

    // Check gross future clock skew
    if assessment
        .warnings
        .iter()
        .any(|w| w.contains("Future timestamp detected"))
        && !json
    {
        println!(
            "WARNING: Material future clock skew detected. Please correct your system clock before repairing."
        );
    }

    if !yes && !is_non_interactive() {
        if !json {
            println!("{}", repair_scope_notice());
        }
        let ans = inquire::Confirm::new(REPAIR_CONFIRM_PROMPT)
            .with_default(false)
            .prompt()
            .unwrap_or(false);
        if !ans {
            if !json {
                println!("Aborted.");
            }
            return Ok(());
        }
    } else if !json {
        println!("{REPAIR_CONFIRM_PROMPT}");
        println!("{}", repair_scope_notice());
    }

    if !json {
        println!("Repairing metadata (staged full index pass)...");
    }

    let outcome = run_repair_pipeline(layout, config, opts)?;
    for warning in &outcome.warnings {
        eprintln!("warning: {warning}");
    }
    if !json {
        let r = &outcome.report;
        println!(
            "Rebuilt {} files, {} symbols, {} file bindings; kept {} historical file records ({} marked deleted).",
            r.files,
            r.symbols,
            r.bindings,
            r.kept_referenced + r.tombstoned,
            r.tombstoned
        );
        println!("Repair successful. Backup: {}", outcome.backup.display());
    }
    Ok(())
}

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use super::super::repair_publish::sqlite_file_uri;
    use super::*;

    #[rstest::rstest]
    #[case::drive(
        r"C:\dev\repo\.ledgerful\state\ledger.db",
        "file:///C:/dev/repo/.ledgerful/state/ledger.db"
    )]
    #[case::verbatim_prefix(r"\\?\C:\dev\ledger.db", "file:///C:/dev/ledger.db")]
    #[case::space_and_percent(
        r"C:\my repo\100%\ledger.db",
        "file:///C:/my%20repo/100%25/ledger.db"
    )]
    #[case::posix("/home/u/repo/ledger.db", "file:///home/u/repo/ledger.db")]
    #[case::query_chars("/tmp/a?b#c&d/ledger.db", "file:///tmp/a%3Fb%23c%26d/ledger.db")]
    fn sqlite_file_uri__encodes_paths(#[case] path: &str, #[case] expected: &str) {
        assert_eq!(sqlite_file_uri(Path::new(path)).expect("uri"), expected);
    }

    fn sample_assessment() -> IndexFreshnessAssessment {
        IndexFreshnessAssessment {
            state: IndexFreshnessState::FreshPopulated,
            empty_reason: None,
            empty_diagnostics: None,
            last_indexed_at: Some("2026-09-17T12:00:00Z".into()),
            days_since_indexed: Some(0),
            indexed_files: 1,
            stale_files: 0,
            unindexed_files: 0,
            sample_paths: Vec::new(),
            source: FreshnessSource::RepositoryMetadata,
            warnings: Vec::new(),
        }
    }

    #[test]
    fn repair_confirm_prompt__is_d7_sentence() {
        assert_eq!(
            REPAIR_CONFIRM_PROMPT,
            "Rebuild the repository index and save a verified backup of the current database? Ledger entries, history, and baselines will be preserved."
        );
    }

    /// Full-mode index commands fail while CI history exists (pre-existing);
    /// the notice must not prescribe them.
    #[rstest::rstest]
    #[case::plain_index("run `ledgerful index`")]
    #[case::full_analyze_graph("`ledgerful index --analyze-graph`")]
    #[case::full_auto_scip("`ledgerful index --auto-scip`")]
    #[case::full_scip("`ledgerful index --scip <PATH>`")]
    fn repair_scope_notice__never_prescribes_full_mode(#[case] full_mode: &str) {
        let notice = repair_scope_notice();
        assert!(!notice.contains(full_mode), "{notice}");
    }

    #[test]
    fn repair_scope_notice__names_only_history_safe_restore_commands() {
        let notice = repair_scope_notice();
        assert!(
            notice.contains("run `ledgerful index --incremental --analyze-graph`"),
            "{notice}"
        );
        assert!(
            notice.contains("`ledgerful index --incremental --auto-scip`")
                && notice.contains("`ledgerful index --incremental --scip <PATH>`"),
            "{notice}"
        );

        assert!(
            notice.contains("Preserved: ledger transactions"),
            "{notice}"
        );
        assert!(
            !notice.to_ascii_lowercase().contains("re-enrich"),
            "must not claim full re-enrichment: {notice}"
        );
    }

    #[test]
    fn repair_preview_json__fresh_assessment__locked_envelope_tokens() {
        let dto = repair_preview_json(&sample_assessment());
        let v = serde_json::to_value(&dto).expect("json");
        assert_eq!(v["schemaVersion"], 1);
        assert_eq!(v["kind"], PREVIEW_KIND);
        assert_eq!(v["executed"], false);
        assert_eq!(v["dryRun"], true);
        assert!(v.get("ok").is_none(), "ok must be omitted: {v}");
        assert_eq!(
            v["proposed"],
            serde_json::json!([PROPOSED_FORCE_FULL_INDEX, PROPOSED_REPLACE_METADATA])
        );
        assert_eq!(v["assessment"]["state"], "FreshPopulated");
        assert_eq!(v["assessment"]["source"], "RepositoryMetadata");
        assert_eq!(v["assessment"]["indexedFiles"], 1);
        assert_eq!(v["assessment"]["staleFiles"], 0);
        assert_eq!(v["assessment"]["unindexedFiles"], 0);
        assert_eq!(v["assessment"]["lastIndexedAt"], "2026-09-17T12:00:00Z");
        assert_eq!(v["assessment"]["daysSinceIndexed"], 0);
        assert!(v["assessment"].get("emptyDiagnostics").is_none());
        assert!(v["assessment"].get("emptyReason").is_none());
        assert!(v["assessment"].get("warnings").is_none());
        assert!(v["assessment"].get("samplePaths").is_none());
        let dumped = serde_json::to_string(&v).expect("dump");
        assert!(!dumped.contains(":null"), "never JSON null: {dumped}");
    }

    #[test]
    fn repair_preview_json__warnings_present__camel_case_omit_empty() {
        let mut assessment = sample_assessment();
        assessment.state = IndexFreshnessState::Indeterminate;
        assessment.warnings = vec!["Malformed timestamp in metadata: not-a-date".into()];
        assessment.last_indexed_at = None;
        assessment.days_since_indexed = None;
        let v = serde_json::to_value(repair_preview_json(&assessment)).expect("json");
        assert_eq!(v["assessment"]["state"], "Indeterminate");
        assert_eq!(
            v["assessment"]["warnings"][0],
            "Malformed timestamp in metadata: not-a-date"
        );
        assert!(v["assessment"].get("lastIndexedAt").is_none());
        assert!(v["assessment"].get("daysSinceIndexed").is_none());
        assert!(v["assessment"].get("emptyDiagnostics").is_none());
    }

    #[test]
    fn repair_preview_json__pretty__one_trailing_newline_shape() {
        let pretty = serde_json::to_string_pretty(&repair_preview_json(&sample_assessment()))
            .expect("pretty");
        assert!(
            pretty.contains('\n'),
            "pretty JSON must be multi-line: {pretty}"
        );
        assert!(pretty.contains("\"kind\": \"indexRepairPreview\""));
        assert!(!pretty.contains("emptyDiagnostics"));
    }
}
