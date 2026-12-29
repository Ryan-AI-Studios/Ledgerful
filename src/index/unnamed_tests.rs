//! Tests that the index can link to a file but cannot name (0833, 0835).
//!
//! `test_mapping` holds tests that are functions and links them by name. Two
//! sources of the index say more. `file_uses` holds what a script test file uses
//! outside any function, such as in the callback of `test(..)`. A resolved row
//! of `structural_edges` holds what a function or method of a test file calls or
//! uses, such as a method of a `unittest` class or a Go test in the package that
//! it tests. Such a link names the test file and no test. Readers put these
//! links beside those of `test_mapping`; no rows are stored for them. A Rust
//! file gives none.

use crate::index::resolve::{Family, file_family};
use crate::index::test_mapping::is_test_path;
use rusqlite::{Connection, ToSql, params_from_iter};

/// The mapping kind of such a link.
pub(crate) const KIND: &str = "FILE_USE";

/// How many keys one query takes.
const CHUNK: usize = 500;

/// One test file that uses one symbol.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct UnnamedTestLink {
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
) -> rusqlite::Result<Vec<UnnamedTestLink>> {
    collect(conn, By::Symbol, symbol_ids)
}

/// The links to the symbols of these files, given by their stored paths.
pub(crate) fn by_tested_files<S: AsRef<str>>(
    conn: &Connection,
    paths: &[S],
) -> rusqlite::Result<Vec<UnnamedTestLink>> {
    let paths: Vec<&str> = paths.iter().map(AsRef::as_ref).collect();
    collect(conn, By::TestedFile, &paths)
}

/// Every link of the index.
pub(crate) fn all(conn: &Connection) -> rusqlite::Result<Vec<UnnamedTestLink>> {
    collect(conn, By::TestFile, &test_files(conn)?)
}

/// Whether the index has one link or more.
pub(crate) fn any(conn: &Connection) -> rusqlite::Result<bool> {
    let mut found = false;
    visit(conn, By::TestFile, &test_files(conn)?, &mut |_| {
        found = true;
        false
    })?;
    Ok(found)
}

/// What the keys of a lookup are. Each query starts there, on an index.
#[derive(Debug, Clone, Copy)]
enum By {
    /// Ids of the used symbols.
    Symbol,
    /// Paths of the files of the used symbols.
    TestedFile,
    /// Ids of the test files.
    TestFile,
}

impl By {
    /// The query of `file_uses` for `list` keys, without its conditions.
    fn uses(self, list: &str) -> (&'static str, String) {
        let column = match self {
            Self::Symbol => "s.id",
            Self::TestedFile => "pf.file_path",
            Self::TestFile => "u.file_id",
        };
        let from = "file_uses u
             JOIN project_files pf_test ON pf_test.id = u.file_id
             JOIN project_symbols s ON s.id = u.callee_symbol_id
             JOIN project_files pf ON pf.id = s.file_id";
        (from, format!("{column} IN ({list})"))
    }

    /// The same for the resolved rows of `structural_edges`. `CROSS JOIN` keeps
    /// the order, so that a repository is not read for the links of a few files.
    fn edges(self, list: &str) -> (&'static str, String) {
        let (from, column) = match self {
            Self::Symbol => (
                "project_symbols s
                 CROSS JOIN structural_edges e ON e.callee_symbol_id = s.id
                 CROSS JOIN project_files pf_test ON pf_test.id = e.caller_file_id
                 CROSS JOIN project_files pf ON pf.id = s.file_id",
                "s.id",
            ),
            Self::TestedFile => (
                "project_files pf
                 CROSS JOIN project_symbols s ON s.file_id = pf.id
                 CROSS JOIN structural_edges e ON e.callee_symbol_id = s.id
                 CROSS JOIN project_files pf_test ON pf_test.id = e.caller_file_id",
                "pf.file_path",
            ),
            Self::TestFile => (
                "project_symbols c
                 CROSS JOIN structural_edges e ON e.caller_symbol_id = c.id
                 CROSS JOIN project_files pf_test ON pf_test.id = e.caller_file_id
                 CROSS JOIN project_symbols s ON s.id = e.callee_symbol_id
                 CROSS JOIN project_files pf ON pf.id = s.file_id",
                "c.file_id",
            ),
        };
        (
            from,
            format!("e.resolution_status = 'RESOLVED' AND {column} IN ({list})"),
        )
    }
}

/// Whether `file_uses` of this file count: a script test.
fn is_script_test(path: &str) -> bool {
    file_family(path) == Some(Family::Script) && is_test_path(path)
}

/// Whether calls from this file count: a test in another language than Rust.
fn is_calling_test(path: &str) -> bool {
    !matches!(file_family(path), None | Some(Family::Rust)) && is_test_path(path)
}

/// The ids of the test files that can give a link, so that a repository without
/// one is read no further.
fn test_files(conn: &Connection) -> rusqlite::Result<Vec<i64>> {
    if !has_table(conn, "file_uses")? && !has_table(conn, "structural_edges")? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT id, file_path FROM project_files WHERE COALESCE(parse_status, '') != 'DELETED'",
    )?;
    let mut rows = stmt.query([])?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next()? {
        if is_calling_test(&row.get::<_, String>(1)?.replace('\\', "/")) {
            ids.push(row.get(0)?);
        }
    }
    Ok(ids)
}

/// Each link once, also when both sources or several callers give it.
fn collect<K: ToSql>(
    conn: &Connection,
    by: By,
    keys: &[K],
) -> rusqlite::Result<Vec<UnnamedTestLink>> {
    let mut links = Vec::new();
    visit(conn, by, keys, &mut |link| {
        links.push(link);
        true
    })?;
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

/// Gives each link of `keys` to `take`, until `take` returns false. An index
/// without one of the two tables has no link from it.
fn visit<K: ToSql>(
    conn: &Connection,
    by: By,
    keys: &[K],
    take: &mut dyn FnMut(UnnamedTestLink) -> bool,
) -> rusqlite::Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let uses = has_table(conn, "file_uses")?;
    let edges = has_table(conn, "structural_edges")?;
    if !uses && !edges {
        return Ok(());
    }
    // A test with a named link to the symbol gives no second entry.
    let unnamed = if has_table(conn, "test_mapping")? {
        "AND NOT EXISTS (SELECT 1 FROM test_mapping tm \
         WHERE tm.tested_symbol_id = s.id AND tm.test_file_id = pf_test.id)"
    } else {
        ""
    };
    let query = |(from, filter): (&str, String)| {
        format!(
            "SELECT DISTINCT pf_test.file_path, pf.file_path, s.symbol_name, s.id, \
                    s.symbol_kind, pf_test.id
             FROM {from}
             WHERE COALESCE(pf_test.parse_status, '') != 'DELETED'
               AND COALESCE(pf.parse_status, '') != 'DELETED'
               AND {filter} {unnamed}"
        )
    };
    for chunk in keys.chunks(CHUNK) {
        let list = vec!["?"; chunk.len()].join(", ");
        if uses && !read(conn, &query(by.uses(&list)), chunk, is_script_test, take)? {
            break;
        }
        if edges && !read(conn, &query(by.edges(&list)), chunk, is_calling_test, take)? {
            break;
        }
    }
    Ok(())
}

/// The rows of one query whose test file counts. False when `take` wants no more.
fn read<K: ToSql>(
    conn: &Connection,
    sql: &str,
    keys: &[K],
    counts: fn(&str) -> bool,
    take: &mut dyn FnMut(UnnamedTestLink) -> bool,
) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params_from_iter(keys))?;
    while let Some(row) = rows.next()? {
        let test_file = row.get::<_, String>(0)?.replace('\\', "/");
        if !counts(&test_file) {
            continue;
        }
        let tested_file = row.get::<_, String>(1)?.replace('\\', "/");
        if is_test_path(&tested_file) {
            continue;
        }
        let link = UnnamedTestLink {
            test_file,
            tested_file,
            symbol: row.get(2)?,
            symbol_id: row.get(3)?,
            symbol_kind: row.get(4)?,
            test_file_id: row.get(5)?,
        };
        if !take(link) {
            return Ok(false);
        }
    }
    Ok(true)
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

    /// A call of `callee` in the function `caller`.
    pub(crate) fn calls(conn: &Connection, caller: i64, callee: i64, status: &str) {
        conn.execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, call_kind, resolution_status)
             SELECT c.id, c.file_id, s.id, s.file_id, 'DIRECT', ?3
             FROM project_symbols c, project_symbols s WHERE c.id = ?1 AND s.id = ?2",
            rusqlite::params![caller, callee, status],
        )
        .unwrap();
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
    use super::fixture::{calls, files, uses};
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

    /// A file with one function or method, and the id of that symbol.
    fn caller(conn: &Connection, id: i64, path: &str, kind: &str) -> i64 {
        conn.execute(
            "INSERT INTO project_files (id, file_path, last_indexed_at) VALUES (?1, ?2, 't')",
            rusqlite::params![id, path],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project_symbols (id, file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at)
             VALUES (?1, ?1, 'caller', 'caller', ?2, 't')",
            rusqlite::params![id, kind],
        )
        .unwrap();
        id
    }

    #[test]
    fn a_resolved_call_of_a_method_or_go_test_gives_a_link() {
        let conn = index();
        let method = caller(&conn, 10, "tests/test_a.py", "Method");
        let go = caller(&conn, 11, "pkg/a_test.go", "Function");
        calls(&conn, method, 1, "RESOLVED");
        calls(&conn, method, 2, "UNRESOLVED");
        calls(&conn, method, 3, "RESOLVED");
        calls(&conn, go, 1, "AMBIGUOUS");
        calls(&conn, go, 2, "RESOLVED");

        let links = all(&conn).unwrap();
        let found: Vec<(&str, &str)> = links
            .iter()
            .map(|link| (link.test_file.as_str(), link.symbol.as_str()))
            .collect();
        assert_eq!(found, [("pkg/a_test.go", "g"), ("tests/test_a.py", "f")]);
        assert!(any(&conn).unwrap());
        assert_eq!(by_symbols(&conn, &[1, 2, 3]).unwrap(), links);
        assert_eq!(by_tested_files(&conn, &["src/a.ts"]).unwrap(), links);
    }

    #[test]
    fn a_call_from_rust_or_from_code_that_is_no_test_gives_no_link() {
        let conn = index();
        let rust = caller(&conn, 10, "tests/b_test.rs", "Function");
        let script = caller(&conn, 11, "scripts/b.py", "Function");
        calls(&conn, rust, 1, "RESOLVED");
        calls(&conn, script, 1, "RESOLVED");
        assert!(!any(&conn).unwrap());
        assert!(all(&conn).unwrap().is_empty());
        assert!(by_symbols(&conn, &[1]).unwrap().is_empty());
        assert!(by_tested_files(&conn, &["src/a.ts"]).unwrap().is_empty());
    }

    #[test]
    fn each_source_links_without_the_table_of_the_other() {
        let conn = index();
        let method = caller(&conn, 10, "tests/test_a.py", "Method");
        calls(&conn, method, 1, "RESOLVED");
        conn.execute("DROP TABLE file_uses", []).unwrap();
        let links = all(&conn).unwrap();
        assert_eq!(links.len(), 1, "{links:?}");
        assert_eq!(links[0].test_file, "tests/test_a.py");
        assert_eq!(by_symbols(&conn, &[1]).unwrap(), links);

        let conn = index();
        uses(&conn, 2, 1);
        conn.execute("DROP TABLE structural_edges", []).unwrap();
        assert!(any(&conn).unwrap());
        assert_eq!(by_symbols(&conn, &[1]).unwrap().len(), 1);
    }

    #[test]
    fn a_call_and_a_use_in_one_file_give_one_entry() {
        let conn = index();
        // A function of a script test calls `f` and `g`, and its callback uses `f`.
        calls(&conn, 4, 1, "RESOLVED");
        calls(&conn, 4, 2, "RESOLVED");
        uses(&conn, 2, 1);
        for links in [all(&conn).unwrap(), by_symbols(&conn, &[1, 2]).unwrap()] {
            let symbols: Vec<&str> = links.iter().map(|link| link.symbol.as_str()).collect();
            assert_eq!(symbols, ["f", "g"], "{links:?}");
        }
    }
}
