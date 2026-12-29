//! Script tests that use a symbol outside any function (0833).
//!
//! The callback of `test(..)` or `it(..)` is no symbol, so `test_mapping` has no
//! row for it, but `file_uses` holds what the file uses. Such a link names the
//! test file and no test. Readers put these links beside those of
//! `test_mapping`; no rows are stored for them.

use crate::index::resolve::{Family, file_family};
use crate::index::test_mapping::is_test_path;
use rusqlite::{Connection, ToSql, params_from_iter};

/// The mapping kind of such a link.
pub(crate) const KIND: &str = "FILE_USE";

/// How many keys one query takes.
const CHUNK: usize = 500;

/// One test file that uses one symbol.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ScriptTestLink {
    pub(crate) test_file: String,
    pub(crate) tested_file: String,
    pub(crate) symbol: String,
    pub(crate) symbol_id: i64,
    pub(crate) symbol_kind: String,
    pub(crate) test_file_id: i64,
}

/// The links to these symbols.
pub(crate) fn by_symbols(
    conn: &Connection,
    symbol_ids: &[i64],
) -> rusqlite::Result<Vec<ScriptTestLink>> {
    by_keys(conn, "s.id", symbol_ids)
}

/// The links to the symbols of these files, given by their stored paths.
pub(crate) fn by_tested_files<S: AsRef<str>>(
    conn: &Connection,
    paths: &[S],
) -> rusqlite::Result<Vec<ScriptTestLink>> {
    let paths: Vec<&str> = paths.iter().map(AsRef::as_ref).collect();
    by_keys(conn, "pf.file_path", &paths)
}

/// Every link of the index.
pub(crate) fn all(conn: &Connection) -> rusqlite::Result<Vec<ScriptTestLink>> {
    let mut links = Vec::new();
    scan::<i64>(conn, "", &[], &mut |link| {
        links.push(link);
        true
    })?;
    links.sort();
    Ok(links)
}

/// Whether the index has one link or more.
pub(crate) fn any(conn: &Connection) -> rusqlite::Result<bool> {
    let mut found = false;
    scan::<i64>(conn, "", &[], &mut |_| {
        found = true;
        false
    })?;
    Ok(found)
}

fn by_keys<K: ToSql>(
    conn: &Connection,
    column: &str,
    keys: &[K],
) -> rusqlite::Result<Vec<ScriptTestLink>> {
    let mut links = Vec::new();
    for chunk in keys.chunks(CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let filter = format!("AND {column} IN ({placeholders})");
        scan(conn, &filter, chunk, &mut |link| {
            links.push(link);
            true
        })?;
    }
    links.sort();
    links.dedup();
    Ok(links)
}

fn has_table(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [name],
        |row| row.get(0),
    )
}

/// Gives each link that `filter` selects to `take`, until `take` returns false.
/// An index without `file_uses` has none.
fn scan<K: ToSql>(
    conn: &Connection,
    filter: &str,
    keys: &[K],
    take: &mut dyn FnMut(ScriptTestLink) -> bool,
) -> rusqlite::Result<()> {
    if !has_table(conn, "file_uses")? {
        return Ok(());
    }
    // A test with a named link to the symbol gives no second entry.
    let unnamed = if has_table(conn, "test_mapping")? {
        "AND NOT EXISTS (SELECT 1 FROM test_mapping tm \
         WHERE tm.tested_symbol_id = u.callee_symbol_id AND tm.test_file_id = u.file_id)"
    } else {
        ""
    };
    let sql = format!(
        "SELECT pf_test.file_path, pf.file_path, s.symbol_name, s.id, s.symbol_kind, u.file_id
         FROM file_uses u
         JOIN project_files pf_test ON pf_test.id = u.file_id
         JOIN project_symbols s ON s.id = u.callee_symbol_id
         JOIN project_files pf ON pf.id = s.file_id
         WHERE COALESCE(pf_test.parse_status, '') != 'DELETED'
           AND COALESCE(pf.parse_status, '') != 'DELETED'
           {unnamed} {filter}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(keys))?;
    while let Some(row) = rows.next()? {
        let test_file = row.get::<_, String>(0)?.replace('\\', "/");
        if file_family(&test_file) != Some(Family::Script) || !is_test_path(&test_file) {
            continue;
        }
        let tested_file = row.get::<_, String>(1)?.replace('\\', "/");
        if is_test_path(&tested_file) {
            continue;
        }
        let link = ScriptTestLink {
            test_file,
            tested_file,
            symbol: row.get(2)?,
            symbol_id: row.get(3)?,
            symbol_kind: row.get(4)?,
            test_file_id: row.get(5)?,
        };
        if !take(link) {
            break;
        }
    }
    Ok(())
}

/// Rows that the tests of the readers share.
#[cfg(test)]
pub(crate) mod fixture {
    use rusqlite::Connection;

    /// Into a migrated index: `src/a.ts` with the functions `f` (id 1) and `g`
    /// (id 2), a helper (3) and a named test (4) in test files, a script and a
    /// Rust test. Nothing uses anything yet.
    pub(crate) fn files(conn: &Connection) {
        for (id, path) in [
            (1, "src/a.ts"),
            (2, "tests/a.test.ts"),
            (3, "scripts/run.ts"),
            (4, "tests/helper.ts"),
            (5, "tests/a_test.rs"),
        ] {
            conn.execute(
                "INSERT INTO project_files (id, file_path, last_indexed_at) VALUES (?1, ?2, 't')",
                rusqlite::params![id, path],
            )
            .unwrap();
        }
        for (id, file, name) in [(1, 1, "f"), (2, 1, "g"), (3, 4, "helper"), (4, 2, "named")] {
            conn.execute(
                "INSERT INTO project_symbols (id, file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at)
                 VALUES (?1, ?2, ?3, ?3, 'Function', 't')",
                rusqlite::params![id, file, name],
            )
            .unwrap();
        }
    }

    pub(crate) fn uses(conn: &Connection, file: i64, symbol: i64) {
        conn.execute(
            "INSERT INTO file_uses (file_id, callee_symbol_id, is_call, line, evidence)
             VALUES (?1, ?2, 0, 1, 'value:f')",
            [file, symbol],
        )
        .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{files, uses};
    use super::*;
    use crate::commands::verify::{TestMappingState, explain_test_mappings};
    use crate::impact::enrichment::blast::{Seed, populate_test_coverage};
    use crate::impact::enrichment::test_gaps::{
        TestGapsOpts, TestGapsStatus, compute_change_set_test_gaps_from_files,
        compute_change_set_test_gaps_from_seeds,
    };
    use crate::index::surface_freshness::probe_named_table;
    use crate::state::migrations::get_migrations;

    fn index() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        files(&conn);
        conn
    }
    #[test]
    fn only_a_script_test_gives_a_link_to_code_that_is_no_test() {
        let conn = index();
        assert!(!any(&conn).unwrap());
        uses(&conn, 3, 1);
        uses(&conn, 5, 1);
        uses(&conn, 2, 3);
        assert!(!any(&conn).unwrap());
        uses(&conn, 2, 1);
        assert!(any(&conn).unwrap());
        let links = all(&conn).unwrap();
        assert_eq!(links.len(), 1, "{links:?}");
        assert_eq!(links[0].test_file, "tests/a.test.ts");
        assert_eq!(links[0].tested_file, "src/a.ts");
        assert_eq!(links[0].symbol, "f");
        assert_eq!(by_symbols(&conn, &[1]).unwrap(), links);
        assert_eq!(by_tested_files(&conn, &["src/a.ts"]).unwrap(), links);
        assert!(by_symbols(&conn, &[2]).unwrap().is_empty());
    }

    #[test]
    fn a_named_link_of_the_same_file_gives_no_second_entry() {
        let conn = index();
        uses(&conn, 2, 1);
        uses(&conn, 2, 2);
        conn.execute(
            "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id, mapping_kind, last_indexed_at)
             VALUES (4, 2, 1, 1, 'IMPORT', 't')",
            [],
        )
        .unwrap();
        let symbols: Vec<String> = all(&conn).unwrap().into_iter().map(|l| l.symbol).collect();
        assert_eq!(symbols, ["g"]);
    }

    #[test]
    fn a_deleted_file_gives_no_link() {
        let conn = index();
        uses(&conn, 2, 1);
        conn.execute(
            "UPDATE project_files SET parse_status = 'DELETED' WHERE id = 2",
            [],
        )
        .unwrap();
        assert!(all(&conn).unwrap().is_empty());
    }

    #[test]
    fn an_index_without_the_table_has_no_link() {
        let conn = Connection::open_in_memory().unwrap();
        assert!(!any(&conn).unwrap());
        assert!(all(&conn).unwrap().is_empty());
        assert!(by_symbols(&conn, &[1]).unwrap().is_empty());
    }

    #[test]
    fn the_readers_of_links_see_a_script_test() {
        let conn = index();
        assert_eq!(
            explain_test_mappings(&conn, "src/a.ts"),
            TestMappingState::TableEmpty
        );
        uses(&conn, 2, 1);

        for entity in ["src/a.ts", "f"] {
            let TestMappingState::Mapped { tests, .. } = explain_test_mappings(&conn, entity)
            else {
                panic!("{entity} has no mapping");
            };
            assert_eq!(tests.len(), 1, "{entity}");
            assert_eq!(tests[0].display_line(), "tests/a.test.ts (FILE_USE)");
            assert_eq!(tests[0].symbol, None);
        }

        let seeds = [Seed {
            change: None,
            symbol_id: 1,
            name: "f".to_string(),
            file_path: "src/a.ts".to_string(),
            qualified_name: None,
        }];
        let (coverage, hints) = populate_test_coverage(&conn, &seeds).unwrap();
        assert_eq!(hints, ["tests/a.test.ts"]);
        assert_eq!(coverage[0].covering_tests[0].mapping_kind, KIND);
        assert_eq!(coverage[0].covering_tests[0].test_symbol, None);

        let opts = TestGapsOpts::default();
        let gaps = compute_change_set_test_gaps_from_seeds(&conn, &seeds, &opts);
        assert_eq!(gaps.status, TestGapsStatus::Available);
        assert_eq!(gaps.mapped_count, 1);
        let gaps = compute_change_set_test_gaps_from_files(&conn, &["src/a.ts"], &opts);
        assert_eq!(gaps.file_mapped_count, 1);

        assert_eq!(probe_named_table(&conn, "test_mapping").rows, 1);
    }
}
