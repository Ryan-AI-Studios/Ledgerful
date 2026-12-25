use crate::impact::packet::ChangedFile;
use crate::index::normalize::normalize_repo_path;
use miette::{IntoDiagnostic, Result};
use rusqlite::Connection;

use crate::index::symbols::SymbolKind;

/// The public symbols of the latest report, for `federate export`. A re-export
/// that only the comparison has is left out: a sibling cannot import `super::*`,
/// and its `use super::*` would count as a use of it.
pub fn get_public_symbols(conn: &Connection) -> Result<Vec<crate::state::storage::StoredSymbol>> {
    let mut stmt = conn
        .prepare(
            "SELECT file_path, symbol_name, symbol_kind, is_public FROM symbols 
             WHERE snapshot_id = (SELECT MAX(id) FROM snapshots) AND is_public = 1
               AND json_extract(metadata, '$.notIndexed') IS NULL
             ORDER BY file_path, symbol_name",
        )
        .into_diagnostic()?;

    let rows = stmt
        .query_map([], |row| {
            Ok(crate::state::storage::StoredSymbol {
                file_path: row.get(0)?,
                name: row.get(1)?,
                kind: match row.get::<_, String>(2)?.as_str() {
                    "Function" => SymbolKind::Function,
                    "Method" => SymbolKind::Method,
                    "Class" => SymbolKind::Class,
                    "Struct" => SymbolKind::Struct,
                    "Enum" => SymbolKind::Enum,
                    "Trait" => SymbolKind::Trait,
                    "Interface" => SymbolKind::Interface,
                    "Type" => SymbolKind::Type,
                    "Variable" => SymbolKind::Variable,
                    "Constant" => SymbolKind::Constant,
                    "Module" => SymbolKind::Module,
                    _ => SymbolKind::Function, // Fallback
                },
                is_public: row.get::<_, i32>(3)? != 0,
            })
        })
        .into_diagnostic()?;

    let mut symbols = Vec::new();
    for symbol in rows {
        symbols.push(symbol.into_diagnostic()?);
    }
    Ok(symbols)
}

pub fn persist_symbols(conn: &Connection, snapshot_id: i64, files: &[ChangedFile]) -> Result<()> {
    for file in files {
        let Some(symbols) = &file.symbols else {
            continue;
        };

        let file_path = normalize_repo_path(&file.path);
        for symbol in symbols {
            let metadata = if symbol.metadata.is_empty() {
                None
            } else {
                serde_json::to_string(&symbol.metadata).ok()
            };

            conn.execute(
                "INSERT INTO symbols (snapshot_id, file_path, symbol_name, symbol_kind, is_public, cognitive_complexity, cyclomatic_complexity, metadata)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                (
                    snapshot_id,
                    &file_path,
                    &symbol.name,
                    format!("{:?}", symbol.kind),
                    symbol.is_public as i32,
                    symbol.cognitive_complexity,
                    symbol.cyclomatic_complexity,
                    metadata,
                ),
            )
            .into_diagnostic()?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::impact::packet::ImpactPacket;
    use crate::index::languages::{parse_symbols, split_reexports};
    use crate::state::storage::StorageManager;
    use std::path::{Path, PathBuf};

    #[test]
    fn exported_interfaces_leave_out_names_of_the_comparison_only() {
        let path = Path::new("lib.rs");
        let text = "pub fn f() {}\npub fn g(notIndexed: u8) -> NotIndexed {}\npub use a::{b, c};\nmod m {\n    pub use super::*;\n}\n";
        let symbols = parse_symbols(path, text).unwrap().unwrap();
        let symbols = split_reexports(path, text, symbols);
        assert!(symbols.iter().any(|s| s.name == "super::*"));
        let mut conn = Connection::open_in_memory().unwrap();
        crate::state::migrations::get_migrations()
            .to_latest(&mut conn)
            .unwrap();
        let storage = StorageManager::init_from_conn(conn);
        let packet = ImpactPacket {
            changes: vec![ChangedFile {
                path: PathBuf::from(path),
                symbols: Some(symbols),
                ..ChangedFile::default()
            }],
            ..ImpactPacket::default()
        };
        storage.save_packet(&packet).unwrap();
        let exported = get_public_symbols(storage.get_connection()).unwrap();
        let names: Vec<_> = exported.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["c", "f", "g"]);
    }
}
