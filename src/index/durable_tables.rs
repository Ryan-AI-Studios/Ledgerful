//! Schema inventory for `index --repair-metadata` (0613, decision D7).
//!
//! Every table in `ledger.db` is classified. The repair may write only the
//! index-owned tables below; everything else (durable, unclassified, and FTS
//! shadow tables) is preserved and digested. [`SchemaInventory::check_dependencies`]
//! fails closed before any write when a trigger, view or foreign key would let
//! a write to an index-owned table reach preserved data.

use miette::{IntoDiagnostic, Result, miette};
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet};

/// Rebuilt from staging, except rows whose id durable history references.
pub(crate) const MIXED_TABLES: [&str; 1] = ["project_files"];

/// Refilled from the staged `full_index()` run.
pub(crate) const REBUILT_TABLES: [&str; 3] = ["project_symbols", "file_bindings", "index_metadata"];

/// Cleared by the repair; refilled by a later `ledgerful index` pass.
pub(crate) const CLEARED_TABLES: [&str; 14] = [
    "project_docs",
    "project_topology",
    "structural_edges",
    "file_uses",
    "api_routes",
    "route_mounts",
    "data_models",
    "symbol_centrality",
    "observability_patterns",
    "test_mapping",
    "ci_gates",
    "env_declarations",
    "env_references",
    "scip_indices",
];

/// Never written by the repair (spec §2a).
pub(crate) const DURABLE_TABLES: [&str; 43] = [
    // Signed ledger and neighbours.
    "transactions",
    "ledger_entries",
    "ledger_fts",
    "token_provenance",
    "transaction_links",
    "chain_head",
    "ledger_recovery_manifest",
    "tx_tombstones",
    "sync_state",
    // Evidence and baselines.
    "analysis_baselines",
    "change_evidence_scopes",
    "change_evidence_names",
    "change_evidence_attestations",
    "change_evidence_prepared",
    "change_evidence_attempts",
    "change_evidence_samples",
    // History and telemetry.
    "snapshots",
    "batches",
    "changed_files",
    "verification_runs",
    "verification_results",
    "symbols",
    "hotspot_history",
    "temporal_coupling_history",
    "hotspot_trends",
    "project_trend_days",
    "command_timings",
    "usage_counters",
    "usage_days",
    "observability_snapshots",
    "test_outcome_history",
    "ci_outcome_history",
    // Config and registration.
    "tech_stack",
    "commit_validators",
    "category_stack_mappings",
    "watcher_patterns",
    "federated_links",
    "federated_dependencies",
    "adr_metadata",
    // Written by other index modes; preserved.
    "embeddings",
    "doc_chunks",
    "api_endpoints",
    "deploy_manifests",
];

/// The only allowed foreign key from a preserved table into a written table:
/// `(child, from, parent, to)`.
pub(crate) const ALLOWED_DURABLE_REFS: [(&str, &str, &str, &str); 1] =
    [("ci_outcome_history", "ci_file_id", "project_files", "id")];

/// Live schema classification of the `main` database.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SchemaInventory {
    /// Present index-owned tables (mixed + rebuilt + cleared).
    pub written: BTreeSet<String>,
    /// Tables whose rows are digested and must not change: durable,
    /// unclassified, and shadow tables. Virtual tables are excluded (their
    /// content lives in their shadow or external-content tables).
    pub preserved: BTreeSet<String>,
    /// Shadow table → owning virtual table.
    pub shadow_owner: BTreeMap<String, String>,
    /// Ordinary tables in no list (preserved at runtime; the guard test fails).
    pub unclassified: BTreeSet<String>,
    /// Fail-closed dependency findings (triggers, views, foreign keys).
    pub violations: Vec<String>,
}

impl SchemaInventory {
    /// Whether `name` is a written table (SQLite identifier rules).
    pub(crate) fn is_written(&self, name: &str) -> bool {
        self.written.iter().any(|t| same_ident(t, name))
    }

    /// The stored spelling of a preserved table, if present.
    pub(crate) fn preserved_name(&self, name: &str) -> Option<&str> {
        self.preserved
            .iter()
            .find(|t| same_ident(t, name))
            .map(String::as_str)
    }

    /// Refuse when any dependency could carry a repair write into preserved data.
    pub(crate) fn check_dependencies(&self) -> Result<()> {
        self.check_dependencies_for("Repair")
    }

    /// [`check_dependencies`](Self::check_dependencies) for another operation
    /// (0620: `"Full index"`). The message names `operation`; for `"Repair"`
    /// it is the repair's original text.
    pub(crate) fn check_dependencies_for(&self, operation: &str) -> Result<()> {
        if self.violations.is_empty() {
            return Ok(());
        }
        Err(miette!(
            "{operation} refused: the database schema has dependencies the {} cannot classify ({}). \
             Nothing was changed.",
            operation.to_lowercase(),
            self.violations.join("; ")
        ))
    }
}

/// Virtual tables the repair knows, with their migrated definition as SQLite
/// stores it. Any other virtual table, or a different definition, is refused.
pub(crate) const CLASSIFIED_VIRTUAL_TABLES: [(&str, &str); 1] = [(
    "ledger_fts",
    "CREATE VIRTUAL TABLE ledger_fts USING fts5(entity, summary, reason, content=ledger_entries, content_rowid=id)",
)];

/// The one identifier comparison for table and column names: SQLite matches
/// identifiers ASCII case-insensitively. Names here are already unquoted
/// (`PRAGMA table_list` / `foreign_key_list` return the bare name).
pub(crate) fn same_ident(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn is_written(name: &str) -> bool {
    MIXED_TABLES
        .iter()
        .chain(REBUILT_TABLES.iter())
        .chain(CLEARED_TABLES.iter())
        .any(|t| same_ident(t, name))
}

/// Normal form for comparing a stored definition: ASCII whitespace runs
/// become one space, spaces next to `(`, `)`, `,` and `=` are dropped, and
/// ASCII letters are upper-cased. Comments and any other difference remain,
/// so they never match.
fn normalize_sql(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut pending_space = false;
    for ch in sql.trim().chars() {
        if ch.is_ascii_whitespace() {
            pending_space = true;
            continue;
        }
        let tight = matches!(ch, '(' | ')' | ',' | '=');
        if pending_space && !tight && !out.ends_with(['(', ')', ',', '=']) && !out.is_empty() {
            out.push(' ');
        }
        pending_space = false;
        out.push(ch.to_ascii_uppercase());
    }
    out.trim_end_matches(';').to_string()
}

/// Check one virtual table against [`CLASSIFIED_VIRTUAL_TABLES`].
fn check_virtual_table(name: &str, sql: Option<&str>) -> Option<String> {
    let Some((_, expected)) = CLASSIFIED_VIRTUAL_TABLES
        .iter()
        .find(|(known, _)| same_ident(known, name))
    else {
        return Some(format!("virtual table `{name}` is not classified"));
    };
    match sql {
        Some(sql) if normalize_sql(sql) == normalize_sql(expected) => None,
        _ => Some(format!(
            "virtual table `{name}` does not match its migrated definition"
        )),
    }
}

/// Quote an SQLite identifier.
pub(crate) fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Build the inventory of the `main` schema from `PRAGMA table_list`,
/// `PRAGMA foreign_key_list` and `sqlite_master` triggers and views.
pub(crate) fn inventory(conn: &Connection) -> Result<SchemaInventory> {
    let mut entries: Vec<(String, String)> = Vec::new();
    {
        let mut stmt = conn.prepare("PRAGMA main.table_list").into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>("name")?, row.get::<_, String>("type")?))
            })
            .into_diagnostic()?;
        for row in rows {
            entries.push(row.into_diagnostic()?);
        }
    }
    // Reserved internals (sqlite_schema, sqlite_sequence, sqlite_stat*) are
    // handled by rule and never classified.
    entries.retain(|(name, _)| !name.to_ascii_lowercase().starts_with("sqlite_"));
    entries.sort();

    let mut inv = SchemaInventory::default();
    let virtuals: Vec<&str> = entries
        .iter()
        .filter(|(_, kind)| kind == "virtual")
        .map(|(name, _)| name.as_str())
        .collect();

    let mut ordinary_tables: Vec<String> = Vec::new();
    for (name, kind) in &entries {
        match kind.as_str() {
            "view" => inv
                .violations
                .push(format!("view `{name}` is not classified")),
            "shadow" => {
                // Owner among virtual tables only: `<owner>_<suffix>`.
                let owner = virtuals
                    .iter()
                    .find(|v| name.starts_with(&format!("{v}_")))
                    .map(|v| (*v).to_string());
                match owner {
                    Some(owner) => {
                        if is_written(&owner) {
                            inv.violations.push(format!(
                                "shadow table `{name}` belongs to written table `{owner}`"
                            ));
                        }
                        inv.shadow_owner.insert(name.clone(), owner);
                    }
                    None => {
                        inv.unclassified.insert(name.clone());
                    }
                }
                inv.preserved.insert(name.clone());
            }
            "virtual" => {
                if is_written(name) {
                    inv.violations
                        .push(format!("virtual table `{name}` is in the written set"));
                } else {
                    let sql: Option<String> = conn
                        .query_row(
                            "SELECT sql FROM main.sqlite_master WHERE type = 'table' AND name = ?1",
                            [name],
                            |r| r.get(0),
                        )
                        .into_diagnostic()?;
                    inv.violations
                        .extend(check_virtual_table(name, sql.as_deref()));
                }
            }
            _ => {
                ordinary_tables.push(name.clone());
                if is_written(name) {
                    inv.written.insert(name.clone());
                } else {
                    if !DURABLE_TABLES.iter().any(|t| same_ident(t, name)) {
                        inv.unclassified.insert(name.clone());
                    }
                    inv.preserved.insert(name.clone());
                }
            }
        }
    }

    // Triggers attached to a written table would turn a repair write into a
    // write elsewhere.
    {
        let mut stmt = conn
            .prepare(
                "SELECT name, tbl_name FROM main.sqlite_master WHERE type = 'trigger' ORDER BY name",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .into_diagnostic()?;
        for row in rows {
            let (trigger, table) = row.into_diagnostic()?;
            if is_written(&table) {
                inv.violations.push(format!(
                    "trigger `{trigger}` is attached to written table `{table}`"
                ));
            }
        }
    }

    // Foreign keys into written tables.
    for child in &ordinary_tables {
        let sql = format!("PRAGMA main.foreign_key_list({})", quote_ident(child));
        let mut stmt = conn.prepare(&sql).into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>("table")?,
                    row.get::<_, String>("from")?,
                    row.get::<_, Option<String>>("to")?,
                    row.get::<_, String>("on_update")?,
                    row.get::<_, String>("on_delete")?,
                ))
            })
            .into_diagnostic()?;
        for row in rows {
            let (parent, from, to, on_update, on_delete) = row.into_diagnostic()?;
            if !is_written(&parent) {
                continue;
            }
            let to = to.unwrap_or_else(|| "rowid".to_string());
            if !on_update.eq_ignore_ascii_case("NO ACTION")
                || !on_delete.eq_ignore_ascii_case("NO ACTION")
            {
                inv.violations.push(format!(
                    "foreign key {child}.{from} -> {parent}.{to} has an ON DELETE/ON UPDATE action"
                ));
            }
            if is_written(child) {
                continue;
            }
            let allowed = ALLOWED_DURABLE_REFS.iter().any(|(c, f, p, t)| {
                same_ident(c, child)
                    && same_ident(f, &from)
                    && same_ident(p, &parent)
                    && same_ident(t, &to)
            });
            if !allowed {
                inv.violations.push(format!(
                    "foreign key {child}.{from} -> {parent}.{to} reaches a written table"
                ));
            }
        }
    }

    Ok(inv)
}

/// File id -> file path (`None` when the record is missing) for every id that
/// preserved history references through an allowed durable reference.
pub(crate) fn history_file_map(
    conn: &Connection,
    inv: &SchemaInventory,
) -> Result<BTreeMap<i64, Option<String>>> {
    let mut map = BTreeMap::new();
    for (child, from, parent, to) in ALLOWED_DURABLE_REFS {
        if !MIXED_TABLES.iter().any(|t| same_ident(t, parent)) {
            continue;
        }
        let Some(child) = inv.preserved_name(child) else {
            continue;
        };
        let sql = format!(
            "SELECT DISTINCT x.{from}, pf.file_path FROM main.{child} x              LEFT JOIN main.{parent} pf ON pf.{to} = x.{from} WHERE x.{from} IS NOT NULL",
            child = quote_ident(child),
            from = quote_ident(from),
            parent = quote_ident(parent),
            to = quote_ident(to)
        );
        let mut stmt = conn.prepare(&sql).into_diagnostic()?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .into_diagnostic()?;
        for row in rows {
            let (id, path) = row.into_diagnostic()?;
            map.insert(id, path);
        }
    }
    Ok(map)
}

/// Whether preserved history references the `project_files` record `id`
/// through an allowed durable reference (0620 §3.2b reconciliation).
pub(crate) fn history_references_file(conn: &Connection, id: i64) -> Result<bool> {
    for (child, from, parent, _to) in ALLOWED_DURABLE_REFS {
        if !same_ident(parent, "project_files") {
            continue;
        }
        let exists: bool = conn
            .query_row(
                // Case-insensitive, as SQLite resolves identifiers.
                "SELECT EXISTS(SELECT 1 FROM main.sqlite_master \
                 WHERE type = 'table' AND name = ?1 COLLATE NOCASE)",
                [child],
                |r| r.get(0),
            )
            .into_diagnostic()?;
        if !exists {
            continue;
        }
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM main.{child} WHERE {from} = ?1)",
            child = quote_ident(child),
            from = quote_ident(from)
        );
        let referenced: bool = conn.query_row(&sql, [id], |r| r.get(0)).into_diagnostic()?;
        if referenced {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use super::*;
    use crate::state::migrations::get_migrations;

    fn migrated() -> Connection {
        let mut conn = Connection::open_in_memory().expect("memory db");
        get_migrations().to_latest(&mut conn).expect("migrate");
        conn
    }

    #[test]
    fn inventory__fully_migrated__exact_partition() {
        let conn = migrated();
        let inv = inventory(&conn).expect("inventory");
        assert!(
            inv.unclassified.is_empty(),
            "unclassified: {:?}",
            inv.unclassified
        );
        assert!(
            inv.violations.is_empty(),
            "violations: {:?}",
            inv.violations
        );
        inv.check_dependencies().expect("clean schema passes");

        let expected_written: BTreeSet<String> = MIXED_TABLES
            .iter()
            .chain(REBUILT_TABLES.iter())
            .chain(CLEARED_TABLES.iter())
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(
            inv.written, expected_written,
            "every index-owned table exists"
        );

        // Every durable table exists, and the preserved set is exactly the
        // durable ordinary tables plus the FTS shadow tables.
        let mut durable_ordinary: BTreeSet<String> =
            DURABLE_TABLES.iter().map(|s| (*s).to_string()).collect();
        durable_ordinary.remove("ledger_fts");
        let shadows: BTreeSet<String> = inv.shadow_owner.keys().cloned().collect();
        let expected_preserved: BTreeSet<String> =
            durable_ordinary.union(&shadows).cloned().collect();
        assert_eq!(inv.preserved, expected_preserved);
        assert!(!shadows.is_empty(), "ledger_fts has shadow tables");
        assert!(
            inv.shadow_owner.values().all(|owner| owner == "ledger_fts"),
            "{:?}",
            inv.shadow_owner
        );
        assert!(!inv.preserved.iter().any(|t| t.starts_with("sqlite_")));
    }

    #[test]
    fn lists__disjoint_and_counts_match_spec() {
        let all: Vec<&str> = MIXED_TABLES
            .iter()
            .chain(REBUILT_TABLES.iter())
            .chain(CLEARED_TABLES.iter())
            .chain(DURABLE_TABLES.iter())
            .copied()
            .collect();
        let unique: BTreeSet<&str> = all.iter().copied().collect();
        assert_eq!(unique.len(), all.len(), "a table is listed twice");
        assert_eq!(
            all.len(),
            61,
            "59 named tables (spec §2a), file_uses (0798) and route_mounts (0889)"
        );
    }

    #[test]
    fn inventory__new_migration_table__reported_unclassified() {
        let conn = migrated();
        conn.execute_batch("CREATE TABLE m64_probe (id INTEGER PRIMARY KEY, v TEXT);")
            .expect("probe");
        let inv = inventory(&conn).expect("inventory");
        assert_eq!(
            inv.unclassified,
            BTreeSet::from(["m64_probe".to_string()]),
            "a new table must be classified"
        );
        assert!(inv.preserved.contains("m64_probe"), "fail-safe: preserved");
    }

    #[test]
    fn inventory__fts_prefixed_ordinary_table__not_hidden_as_shadow() {
        let conn = migrated();
        conn.execute_batch("CREATE TABLE ledger_fts_probe (id INTEGER PRIMARY KEY);")
            .expect("probe");
        let inv = inventory(&conn).expect("inventory");
        assert_eq!(
            inv.unclassified,
            BTreeSet::from(["ledger_fts_probe".to_string()])
        );
        assert!(!inv.shadow_owner.contains_key("ledger_fts_probe"));
    }

    #[test]
    fn inventory__trigger_on_written_table__fails_closed() {
        let conn = migrated();
        conn.execute_batch(
            "CREATE TRIGGER probe_trg AFTER DELETE ON project_symbols BEGIN \
             INSERT INTO usage_counters(command_name, count) VALUES ('x', 1); END;",
        )
        .expect("trigger");
        let inv = inventory(&conn).expect("inventory");
        let err = inv.check_dependencies().expect_err("must refuse");
        assert!(err.to_string().contains("probe_trg"), "{err}");
    }

    #[test]
    fn inventory__view__fails_closed() {
        let conn = migrated();
        conn.execute_batch("CREATE VIEW probe_view AS SELECT file_path FROM project_files;")
            .expect("view");
        let inv = inventory(&conn).expect("inventory");
        let err = inv.check_dependencies().expect_err("must refuse");
        assert!(err.to_string().contains("probe_view"), "{err}");
    }

    #[test]
    fn inventory__new_durable_fk_into_project_files__fails_closed() {
        let conn = migrated();
        conn.execute_batch(
            "CREATE TABLE probe_history (id INTEGER PRIMARY KEY, \
             file_id INTEGER REFERENCES project_files(id));",
        )
        .expect("fk table");
        let inv = inventory(&conn).expect("inventory");
        let err = inv.check_dependencies().expect_err("must refuse");
        assert!(err.to_string().contains("probe_history.file_id"), "{err}");
    }

    #[test]
    fn inventory__cascade_into_written_table__fails_closed() {
        let conn = migrated();
        conn.execute_batch(
            "CREATE TABLE ci_gates_probe (id INTEGER PRIMARY KEY, \
             sym INTEGER REFERENCES project_symbols(id) ON DELETE CASCADE);",
        )
        .expect("fk table");
        let inv = inventory(&conn).expect("inventory");
        let err = inv.check_dependencies().expect_err("must refuse");
        assert!(err.to_string().contains("ON DELETE"), "{err}");
    }

    /// 0620: the repair text is byte-identical; the full index names itself.
    #[test]
    fn check_dependencies_for__operation_name__in_message() {
        let conn = migrated();
        conn.execute_batch("CREATE VIEW probe_view AS SELECT file_path FROM project_files;")
            .expect("view");
        let inv = inventory(&conn).expect("inventory");
        assert_eq!(
            inv.check_dependencies()
                .expect_err("repair refuses")
                .to_string(),
            "Repair refused: the database schema has dependencies the repair cannot classify \
             (view `probe_view` is not classified). Nothing was changed."
        );
        assert_eq!(
            inv.check_dependencies_for("Full index")
                .expect_err("full index refuses")
                .to_string(),
            "Full index refused: the database schema has dependencies the full index cannot \
             classify (view `probe_view` is not classified). Nothing was changed."
        );
        let clean = inventory(&migrated()).expect("inventory");
        clean
            .check_dependencies_for("Full index")
            .expect("a clean schema passes");
    }

    #[test]
    fn cleared_by_full_index__equals_cleared_rebuilt_and_mixed() {
        let from_full_index: BTreeSet<&str> =
            crate::index::orchestrator::lifecycle::CLEARED_BY_FULL_INDEX
                .iter()
                .copied()
                .collect();
        let expected: BTreeSet<&str> = CLEARED_TABLES
            .iter()
            .chain(REBUILT_TABLES.iter().filter(|t| **t != "index_metadata"))
            .chain(MIXED_TABLES.iter())
            .copied()
            .collect();
        assert_eq!(from_full_index, expected);
        assert_eq!(
            crate::index::orchestrator::lifecycle::CLEARED_BY_FULL_INDEX.len(),
            17
        );
    }

    #[rstest::rstest]
    #[case::external_content_into_written(
        "CREATE VIRTUAL TABLE probe_fts USING fts5(file_path, content='project_files');",
        "probe_fts"
    )]
    #[case::unclassified_virtual(
        "CREATE VIRTUAL TABLE probe_plain_fts USING fts5(body);",
        "probe_plain_fts"
    )]
    #[case::fk_upper_case_parent(
        "CREATE TABLE probe_upper (id INTEGER PRIMARY KEY, f INTEGER REFERENCES PROJECT_FILES(id));",
        "probe_upper"
    )]
    #[case::fk_quoted_mixed_case_parent(
        "CREATE TABLE probe_quoted (id INTEGER PRIMARY KEY, f INTEGER REFERENCES \"Project_Files\"(id));",
        "probe_quoted"
    )]
    fn inventory__round2_dependency__fails_closed(#[case] ddl: &str, #[case] named: &str) {
        let conn = migrated();
        conn.execute_batch(ddl).expect("ddl");
        let inv = inventory(&conn).expect("inventory");
        let err = inv.check_dependencies().expect_err("must refuse");
        assert!(err.to_string().contains(named), "{err}");
    }

    #[rstest::rstest]
    #[case::content_rebound(
        "CREATE VIRTUAL TABLE ledger_fts USING fts5(entity, summary, reason, content=transactions);"
    )]
    #[case::comment_embedded_using(
        "CREATE VIRTUAL TABLE ledger_fts /* USING fts5(entity, summary, reason, content=ledger_entries, content_rowid=id) */ USING fts5(file_path, content=project_files);"
    )]
    #[case::extra_option(
        "CREATE VIRTUAL TABLE ledger_fts USING fts5(entity, summary, reason, content=ledger_entries, content_rowid=id, prefix=2);"
    )]
    fn inventory__ledger_fts_not_migrated_definition__fails_closed(#[case] ddl: &str) {
        let conn = migrated();
        conn.execute_batch(&format!("DROP TABLE ledger_fts; {ddl}"))
            .expect("redefine ledger_fts");
        let inv = inventory(&conn).expect("inventory");
        let err = inv.check_dependencies().expect_err("must refuse");
        assert!(err.to_string().contains("ledger_fts"), "{err}");
    }

    #[test]
    fn inventory__ledger_fts_reformatted_migrated_definition__accepted() {
        let conn = migrated();
        conn.execute_batch(
            "DROP TABLE ledger_fts;
             create virtual table   ledger_fts
                using FTS5 ( entity ,summary, reason,
                  content = ledger_entries,content_rowid=id );",
        )
        .expect("reformatted ledger_fts");
        let inv = inventory(&conn).expect("inventory");
        inv.check_dependencies()
            .expect("equivalent definition is accepted");
    }
}
