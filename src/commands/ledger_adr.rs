use camino::Utf8PathBuf;
use miette::{IntoDiagnostic, Result};
use owo_colors::{OwoColorize, Stream, Style};
use std::fs;

use crate::cli::AdrSubcommands;
use crate::commands::helpers::{get_layout, load_ledger_config};
use crate::ledger::adr::{DECISION_CONDITION, generate_madr_content, slugify_summary};
use crate::ledger::db::LedgerDb;
use crate::ledger::federation::is_own_entry;
use crate::ledger::transaction::TransactionManager;
use crate::ledger::types::{AdrMetadataUpdate, AdrStatus};
use crate::output::json;
use crate::output::table::{
    TableStyleKind, build_premium_table_with_style, prepare_width_aware_table, resolve_table_style,
};
use crate::state::storage::StorageManager;
use serde::Serialize;
use std::io::Write;

/// How much of a transaction ID the table of `ledger adr list` shows.
const SHOWN_ID_LEN: usize = 8;

/// The decision that `given` names: its transaction ID or the start of it.
fn resolve_decision_id(conn: &rusqlite::Connection, given: &str) -> Result<String> {
    let db = LedgerDb::new(conn);
    let refused = || {
        miette::miette!(
            "'{given}' is not the ID of a decision. Nothing was changed. \
             `ledgerful ledger adr list` shows the decisions and their IDs."
        )
    };
    // A short number is a row number, which the list showed before. It names no
    // decision, also where a transaction ID happens to start with it.
    if given.len() < SHOWN_ID_LEN && given.chars().all(|c| c.is_ascii_digit()) {
        return Err(refused());
    }
    let exact = db
        .get_transaction(given)
        .map_err(|e| miette::miette!("{}", e))?;
    let tx_id = match exact {
        Some(tx) => tx.tx_id,
        None => {
            let mut matches = db
                .resolve_tx_id_fuzzy(given)
                .map_err(|e| miette::miette!("{}", e))?;
            if matches.len() > 1 {
                return Err(miette::miette!(
                    "Ambiguous transaction ID prefix '{given}': matched {}. Nothing was changed. \
                     `ledgerful ledger adr list` shows the decisions and their IDs.",
                    matches.join(", ")
                ));
            }
            matches.pop().ok_or_else(refused)?
        }
    };
    if !db
        .is_decision(&tx_id)
        .map_err(|e| miette::miette!("{}", e))?
    {
        return Err(refused());
    }
    Ok(tx_id)
}

pub fn execute_ledger_adr(subcommand: AdrSubcommands) -> Result<()> {
    let layout = get_layout()?;
    let mut storage = StorageManager::init_with_layout(&layout)?;
    let config = load_ledger_config(&layout)?;
    let mut manager = TransactionManager::new(&mut storage, layout.root.clone().into(), config);

    match subcommand {
        AdrSubcommands::Export { output, days } => {
            execute_export(&manager, Some(Utf8PathBuf::from(output)), days, &layout)
        }
        AdrSubcommands::UpdateStatus { adr_id, status } => {
            let full_id = resolve_decision_id(manager.get_connection(), &adr_id)?;
            manager
                .update_adr_metadata(
                    &full_id,
                    AdrMetadataUpdate {
                        status: Some(status),
                        ..Default::default()
                    },
                )
                .map_err(|e| miette::miette!("{}", e))?;
            println!("Updated ADR {} status to {:?}", full_id, status);
            Ok(())
        }
        AdrSubcommands::Link { adr_id, supersedes } => {
            let full_id = resolve_decision_id(manager.get_connection(), &adr_id)?;
            let full_supersedes = resolve_decision_id(manager.get_connection(), &supersedes)?;
            manager
                .link_adr_supersedes(&full_id, &full_supersedes)
                .map_err(|e| miette::miette!("{}", e))?;
            println!("Linked ADR {} as superseding {}", full_id, full_supersedes);
            Ok(())
        }
        AdrSubcommands::Review { adr_id, message } => {
            let full_id = resolve_decision_id(manager.get_connection(), &adr_id)?;
            let now = chrono::Utc::now().to_rfc3339();
            manager
                .update_adr_metadata(
                    &full_id,
                    AdrMetadataUpdate {
                        reviewed_at: Some(now.clone()),
                        ..Default::default()
                    },
                )
                .map_err(|e| miette::miette!("{}", e))?;
            println!(
                "Recorded review for ADR {} at {} {}",
                full_id,
                now,
                message.unwrap_or_default()
            );
            Ok(())
        }
        AdrSubcommands::List { json, status } => execute_ledger_adr_list(&storage, json, status),
    }
}

fn execute_export(
    manager: &TransactionManager,
    output_dir: Option<Utf8PathBuf>,
    days: Option<u64>,
    layout: &crate::state::layout::Layout,
) -> Result<()> {
    let mut entries = manager
        .get_adr_entries(days)
        .map_err(|e| miette::miette!("{}", e))?;
    // The decision of a linked project is no decision of this one.
    entries.retain(is_own_entry);

    if entries.is_empty() {
        println!(
            "{}",
            "No architectural decisions found to export."
                .if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold()))
        );
        return Ok(());
    }

    let out_dir = output_dir.unwrap_or_else(|| layout.root.join("docs/adr"));

    let db = LedgerDb::new(manager.get_connection());
    let mut prepared = Vec::with_capacity(entries.len());
    for entry in entries {
        let lifecycle = match db.get_adr_metadata(&entry.tx_id) {
            Ok(Some(metadata)) => metadata.status,
            Ok(None) => AdrStatus::Proposed,
            Err(e) => {
                return Err(miette::miette!(
                    "Failed to read ADR metadata for {}: {e}",
                    entry.tx_id
                ));
            }
        };
        prepared.push((entry, lifecycle));
    }

    if !out_dir.exists() {
        fs::create_dir_all(&out_dir).into_diagnostic()?;
    }

    let mut count = 0;
    for (entry, lifecycle) in prepared {
        let slug = slugify_summary(&entry.summary);
        let filename = format!("{:04}-{}.md", entry.id, slug);
        let file_path = out_dir.join(filename);
        let content = generate_madr_content(&entry, lifecycle);
        fs::write(&file_path, content).into_diagnostic()?;
        count += 1;
    }

    println!("Successfully exported {} ADR(s) to {}", count, out_dir);
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LedgerAdrListJson {
    schema_version: u32,
    kind: &'static str,
    result_count: usize,
    items: Vec<LedgerAdrListItem>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LedgerAdrListItem {
    id: i64,
    tx_id: String,
    entity: String,
    status: String,
    title: String,
    committed_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    supersedes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    superseded_by: Option<String>,
}

struct AdrListRow {
    id: i64,
    tx_id: String,
    entity: String,
    status: String,
    title: String,
    committed_at: String,
    supersedes: Option<String>,
    superseded_by: Option<String>,
}

fn execute_ledger_adr_list(
    storage: &StorageManager,
    json_mode: bool,
    status_filter: Option<AdrStatus>,
) -> Result<()> {
    let rows = load_adr_list_rows(storage, status_filter)?;

    if json_mode {
        return json::emit(&LedgerAdrListJson {
            schema_version: 1,
            kind: "ledgerAdr",
            result_count: rows.len(),
            items: rows.iter().map(adr_list_item).collect(),
        });
    }

    if rows.is_empty() {
        println!(
            "{}",
            "No ADRs found.".if_supports_color(Stream::Stdout, |s| s.yellow())
        );
        return Ok(());
    }

    let style = resolve_table_style();
    let mut stdout = std::io::stdout();
    print_ledger_adr_table_to(&mut stdout, &rows, style).map_err(|e| miette::miette!("{e}"))?;
    Ok(())
}

fn format_adr_created_display(committed_at: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(committed_at) {
        Ok(dt) => dt
            .with_timezone(&chrono::Utc)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string(),
        Err(_) => committed_at.chars().take(19).collect(),
    }
}

fn build_ledger_adr_table(
    rows: &[AdrListRow],
    style: TableStyleKind,
) -> crate::output::table::Table {
    let mut table =
        build_premium_table_with_style(style, ["ID", "Entity", "Status", "Title", "Created"]);
    prepare_width_aware_table(&mut table, style);
    for row in rows {
        table.add_row(vec![
            row.tx_id
                .chars()
                .take(SHOWN_ID_LEN)
                .collect::<String>()
                .if_supports_color(Stream::Stdout, |s| s.yellow())
                .to_string(),
            row.entity
                .if_supports_color(Stream::Stdout, |s| s.cyan())
                .to_string(),
            row.status.clone(),
            row.title.clone(),
            format_adr_created_display(&row.committed_at)
                .if_supports_color(Stream::Stdout, |s| s.dimmed())
                .to_string(),
        ]);
    }
    table
}

fn print_ledger_adr_table_to(
    out: &mut dyn Write,
    rows: &[AdrListRow],
    style: TableStyleKind,
) -> std::io::Result<()> {
    let table = build_ledger_adr_table(rows, style);
    writeln!(out, "{table}")
}

fn load_adr_list_rows(
    storage: &StorageManager,
    status_filter: Option<AdrStatus>,
) -> Result<Vec<AdrListRow>> {
    let conn = storage.get_connection();
    let mut stmt = conn
        .prepare(&format!(
            "SELECT le.id, le.tx_id, le.entity, COALESCE(am.status, 'proposed'), le.summary,
                    le.committed_at, am.supersedes, am.superseded_by
             FROM ledger_entries le
             LEFT JOIN adr_metadata am ON le.tx_id = am.adr_id
             WHERE {DECISION_CONDITION}
             ORDER BY le.committed_at DESC, le.tx_id DESC"
        ))
        .map_err(|e| miette::miette!("Failed to query ADRs: {}", e))?;

    let mut rows = stmt
        .query_map([], |row| {
            Ok(AdrListRow {
                id: row.get(0)?,
                tx_id: row.get(1)?,
                entity: row.get(2)?,
                status: row.get(3)?,
                title: row.get(4)?,
                committed_at: row.get(5)?,
                supersedes: row.get(6)?,
                superseded_by: row.get(7)?,
            })
        })
        .map_err(|e| miette::miette!("Failed to read ADRs: {}", e))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| miette::miette!("Failed to collect ADRs: {}", e))?;

    if let Some(wanted) = status_filter {
        let wanted = serde_json::to_string(&wanted)
            .map_err(|e| miette::miette!("Failed to serialize ADR status: {e}"))?
            .trim_matches('"')
            .to_string();
        rows.retain(|row| row.status == wanted);
    }
    Ok(rows)
}

fn adr_list_item(row: &AdrListRow) -> LedgerAdrListItem {
    LedgerAdrListItem {
        id: row.id,
        tx_id: row.tx_id.clone(),
        entity: row.entity.clone(),
        status: row.status.clone(),
        title: row.title.clone(),
        committed_at: row.committed_at.clone(),
        supersedes: nonempty_opt(&row.supersedes),
        superseded_by: nonempty_opt(&row.superseded_by),
    }
}

fn nonempty_opt(value: &Option<String>) -> Option<String> {
    value
        .as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use super::*;

    #[test]
    fn adr_list_json_kind_ledger_adr() {
        let item = adr_list_item(&AdrListRow {
            id: 7,
            tx_id: "aabbccdd".into(),
            entity: "docs/arch.md".into(),
            status: "proposed".into(),
            title: "Decide".into(),
            committed_at: "2026-01-01T00:00:00Z".into(),
            supersedes: Some("older".into()),
            superseded_by: None,
        });
        let body = serde_json::to_value(&LedgerAdrListJson {
            schema_version: 1,
            kind: "ledgerAdr",
            result_count: 1,
            items: vec![item],
        })
        .expect("json");
        assert_eq!(body["schemaVersion"], 1);
        assert_eq!(body["kind"], "ledgerAdr");
        assert_eq!(body["resultCount"], 1);
        assert_eq!(body["items"][0]["id"], 7);
        assert!(body["items"][0]["id"].is_number());
        assert_eq!(body["items"][0]["txId"], "aabbccdd");
        assert_eq!(body["items"][0]["supersedes"], "older");
        assert!(body["items"][0].get("supersededBy").is_none());
    }

    #[test]
    fn adr_list_omits_supersedes_when_unlinked() {
        let item = adr_list_item(&AdrListRow {
            id: 1,
            tx_id: "tx".into(),
            entity: "docs/arch.md".into(),
            status: "accepted".into(),
            title: "Decide".into(),
            committed_at: "2026-01-01T00:00:00Z".into(),
            supersedes: Some("  ".into()),
            superseded_by: None,
        });
        let value = serde_json::to_value(item).expect("item");
        assert!(value.get("supersedes").is_none());
        assert!(value.get("supersededBy").is_none());
    }

    #[test]
    fn adr_list_status_filter_proposed() {
        let wanted = serde_json::to_string(&AdrStatus::Proposed)
            .expect("status")
            .trim_matches('"')
            .to_string();
        assert_eq!(wanted, "proposed");
        let rows = [
            AdrListRow {
                id: 1,
                tx_id: "a".into(),
                entity: "docs/a.md".into(),
                status: "proposed".into(),
                title: "A".into(),
                committed_at: "2026-01-02T00:00:00Z".into(),
                supersedes: None,
                superseded_by: None,
            },
            AdrListRow {
                id: 2,
                tx_id: "b".into(),
                entity: "docs/b.md".into(),
                status: "accepted".into(),
                title: "B".into(),
                committed_at: "2026-01-01T00:00:00Z".into(),
                supersedes: None,
                superseded_by: None,
            },
        ];
        let filtered: Vec<_> = rows
            .into_iter()
            .filter(|row| row.status == wanted)
            .collect();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, 1);
    }

    #[test]
    fn format_adr_created_display__rfc3339_nanos__seconds() {
        assert_eq!(
            format_adr_created_display("2026-07-28T22:42:33.471971900+00:00"),
            "2026-07-28 22:42:33"
        );
        assert_eq!(
            format_adr_created_display("2026-07-28T22:42:33Z"),
            "2026-07-28 22:42:33"
        );
    }

    #[test]
    fn print_ledger_adr_table_ascii__force_no_tty_width_bound() {
        let rows = vec![AdrListRow {
            id: 1,
            tx_id: "aaaaaaaa".into(),
            entity: "src/very/long/path/that/should/wrap/or/truncate.rs".into(),
            status: "proposed".into(),
            title: "A".repeat(700),
            committed_at: "2026-07-28T22:42:33.471971900+00:00".into(),
            supersedes: None,
            superseded_by: None,
        }];
        let mut table = build_ledger_adr_table(&rows, TableStyleKind::Ascii);
        table.force_no_tty();
        table.set_width(120);
        let rendered = table.to_string();
        assert!(
            rendered.lines().all(|line| line.chars().count() <= 120) || rendered.contains("..."),
            "expected wrap or ASCII '...', got:\n{rendered}"
        );
        assert!(
            !rendered.contains('…'),
            "Ascii ADR table must not emit U+2026:\n{rendered}"
        );
        assert!(rendered.contains("2026-07-28 22:42:33"), "{rendered}");
        assert!(!rendered.contains("471971900"), "{rendered}");
    }

    #[test]
    fn ledger_adr_table__id_column__is_what_the_commands_take() {
        let rows = vec![AdrListRow {
            id: 7,
            tx_id: "0123abcd-1111-2222-3333-444455556666".into(),
            entity: "docs/arch.md".into(),
            status: "proposed".into(),
            title: "Decide".into(),
            committed_at: "2026-01-01T00:00:00Z".into(),
            supersedes: None,
            superseded_by: None,
        }];
        let mut table = build_ledger_adr_table(&rows, TableStyleKind::Ascii);
        table.force_no_tty();
        table.set_width(120);
        let rendered = table.to_string();
        assert!(rendered.contains("0123abcd"), "{rendered}");
        assert!(!rendered.contains("0123abcd-"), "{rendered}");
    }

    fn insert_entry(conn: &rusqlite::Connection, tx_id: &str, category: &str, entry_type: &str) {
        conn.execute(
            "INSERT INTO transactions (tx_id, status, category, entity, entity_normalized, session_id, source, started_at) \
             VALUES (?1, 'COMMITTED', ?2, 'a.md', 'a.md', 's', 'CLI', '2026-01-01T00:00:00Z')",
            [tx_id, category],
        )
        .expect("transaction");
        conn.execute(
            "INSERT INTO ledger_entries (tx_id, category, entry_type, entity, entity_normalized, change_type, summary, reason, committed_at) \
             VALUES (?1, ?2, ?3, 'a.md', 'a.md', 'MODIFY', 's', 'r', '2026-01-01T00:00:00Z')",
            [tx_id, category, entry_type],
        )
        .expect("entry");
    }

    #[test]
    fn resolve_decision_id__only_a_decision__never_a_row_number() {
        let dir = tempfile::tempdir().expect("tempdir");
        let storage = StorageManager::init(&dir.path().join("ledger.db")).expect("storage");
        let conn = storage.get_connection();
        let decision = "4abcdef0-0000-0000-0000-000000000000";
        let numbered = "12345678-0000-0000-0000-000000000000";
        let chore = "5abcdef0-0000-0000-0000-000000000000";
        insert_entry(conn, decision, "ARCHITECTURE", "ARCHITECTURE");
        insert_entry(conn, numbered, "ARCHITECTURE", "ARCHITECTURE");
        insert_entry(conn, chore, "CHORE", "IMPLEMENTATION");
        insert_entry(conn, "6a000000-1", "ARCHITECTURE", "ARCHITECTURE");
        insert_entry(conn, "6a000000-2", "CHORE", "IMPLEMENTATION");

        for (given, wanted) in [
            (decision, decision),
            ("4abcdef0", decision),
            ("4a", decision),
            // Digits only, but as long as the list shows: an ID.
            ("12345678", numbered),
        ] {
            assert_eq!(resolve_decision_id(conn, given).expect(given), wanted);
        }
        // "4" and "1234567" each start one decision, and are row numbers.
        for given in ["4", "1234567", "5abcdef0", chore, "ffff", ""] {
            let error = resolve_decision_id(conn, given).expect_err(given);
            let error = error.to_string();
            assert!(error.contains("ledger adr list"), "{given}: {error}");
        }
        let error = resolve_decision_id(conn, "6a").expect_err("two matches");
        assert!(error.to_string().contains("Ambiguous"), "{error}");
    }

    #[test]
    fn adr_list_json_item_committed_at_full_rfc3339() {
        let row = AdrListRow {
            id: 1,
            tx_id: "aa".into(),
            entity: "e".into(),
            status: "proposed".into(),
            title: "t".into(),
            committed_at: "2026-07-28T22:42:33.471971900+00:00".into(),
            supersedes: None,
            superseded_by: None,
        };
        let item = adr_list_item(&row);
        let a = serde_json::to_string(&item).expect("json");
        let b = serde_json::to_string(&item).expect("json");
        assert_eq!(a, b);
        assert!(a.contains("2026-07-28T22:42:33.471971900+00:00"));
    }
}
