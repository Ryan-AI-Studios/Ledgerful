//! Which callers of edited code are tests (0782).

use crate::impact::packet::StructuralCoupling;
use crate::impact::path_class::normalize_path;
use crate::index::languages::rust::symbols::cfg_attr_is_exact_test;
use crate::index::test_mapping::is_test_path;
use miette::{IntoDiagnostic, Result};
use rusqlite::Connection;
use std::collections::HashMap;

struct Row {
    name: String,
    start: Option<i64>,
    end: Option<i64>,
    /// The parser saw a test attribute on it.
    marked: bool,
    /// `#[cfg(test)]` stands on it, such as on a test module.
    test_only: bool,
}

/// Sets `caller_is_test` for a caller in a test file, a function with a test
/// attribute, and any function inside an item that is compiled for tests only.
/// Of several symbols with the name of the caller in its file, all must be so.
///
/// Not from `entrypoint_kind`: it goes by the bare name, so `charge` can have it
/// from a test `charge` of the same file, and `test_connection` from its name.
/// Nothing is set when the index cannot be read.
pub(crate) fn mark_test_callers(
    conn: &Connection,
    couplings: &mut [StructuralCoupling],
) -> Result<()> {
    let mut files: HashMap<String, Vec<Row>> = HashMap::new();
    let mut flags = Vec::with_capacity(couplings.len());
    for coupling in couplings.iter() {
        let path = normalize_path(&coupling.caller_file_path.to_string_lossy());
        if is_test_file(&path) {
            flags.push(true);
            continue;
        }
        if !files.contains_key(&path) {
            files.insert(path.clone(), rows_of(conn, &path)?);
        }
        let rows = &files[&path];
        let mut named = rows
            .iter()
            .filter(|row| row.name == coupling.caller_symbol_name)
            .peekable();
        flags
            .push(named.peek().is_some() && named.all(|row| row.marked || in_test_item(row, rows)));
    }
    for (coupling, is_test) in couplings.iter_mut().zip(flags) {
        coupling.caller_is_test = is_test;
    }
    Ok(())
}

/// [`is_test_path`], and by name in any language: `tests.py` as in Django,
/// `conftest.py`, `b_test.cc`, `b.test.mts`.
fn is_test_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    is_test_path(path)
        || matches!(stem, "tests" | "conftest")
        || ["_test", "_tests", ".test", ".spec"]
            .iter()
            .any(|end| stem.ends_with(end))
}

fn in_test_item(row: &Row, rows: &[Row]) -> bool {
    let (Some(start), Some(end)) = (row.start, row.end) else {
        return row.test_only;
    };
    rows.iter().any(|outer| {
        outer.test_only
            && outer.start.is_some_and(|from| from <= start)
            && outer.end.is_some_and(|to| end <= to)
    })
}

fn rows_of(conn: &Connection, path: &str) -> Result<Vec<Row>> {
    let mut statement = conn
        .prepare_cached(
            "SELECT ps.symbol_name, ps.byte_start, ps.byte_end, ps.metadata
             FROM project_symbols ps
             JOIN project_files pf ON ps.file_id = pf.id
             WHERE pf.file_path = ?1",
        )
        .into_diagnostic()?;
    let rows = statement
        .query_map([path], |row| {
            let metadata: Option<String> = row.get(3)?;
            let metadata: serde_json::Value = metadata
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default();
            Ok(Row {
                name: row.get(0)?,
                start: row.get(1)?,
                end: row.get(2)?,
                marked: metadata["test"] == "true",
                test_only: metadata["cfg"].as_str().is_some_and(cfg_attr_is_exact_test),
            })
        })
        .into_diagnostic()?;
    rows.collect::<rusqlite::Result<_>>().into_diagnostic()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const TEST: &str = r#"{"test":"true"}"#;
    const TEST_ITEM: &str = r##"{"cfg":"#[cfg(test)]"}"##;

    fn database() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::state::migrations::get_migrations()
            .to_latest(&mut conn)
            .unwrap();
        conn
    }

    /// (name, kind in the index, bytes, metadata)
    type Symbol<'a> = (&'a str, &'a str, Option<(i64, i64)>, Option<&'a str>);

    fn is_test(path: &str, symbols: &[Symbol<'_>]) -> bool {
        let conn = database();
        conn.execute(
            "INSERT INTO project_files (file_path, parse_status, last_indexed_at)
             VALUES (?1, 'OK', '2026-01-01T00:00:00Z')",
            [path],
        )
        .unwrap();
        let file = conn.last_insert_rowid();
        for (n, (name, kind, bytes, metadata)) in symbols.iter().enumerate() {
            conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind,
                     entrypoint_kind, byte_start, byte_end, metadata, last_indexed_at)
                 VALUES (?1, ?2, ?3, 'Function', ?4, ?5, ?6, ?7, '2026-01-01T00:00:00Z')",
                rusqlite::params![
                    file,
                    format!("{n}.{name}"),
                    name,
                    kind,
                    bytes.map(|b| b.0),
                    bytes.map(|b| b.1),
                    metadata
                ],
            )
            .unwrap();
        }
        let mut couplings = [StructuralCoupling {
            caller_symbol_name: "charge".to_string(),
            callee_symbol_name: "price".to_string(),
            caller_file_path: PathBuf::from(path),
            caller_is_test: false,
        }];
        mark_test_callers(&conn, &mut couplings).unwrap();
        couplings[0].caller_is_test
    }

    #[test]
    fn a_test_is_known_by_its_file_its_attribute_or_the_item_around_it() {
        let module = ("tests", "INTERNAL", Some((100, 200)), Some(TEST_ITEM));
        let inside = Some((120, 150));
        let outside = Some((0, 50));
        let production = ("charge", "TEST", outside, None);
        let cases: [(&str, &[Symbol<'_>], bool); 11] = [
            ("tests/billing.rs", &[], true),
            ("src/billing.rs", &[], false),
            (
                "src/billing.rs",
                &[("charge", "INTERNAL", outside, None)],
                false,
            ),
            // The index took its kind from a test of the same name.
            ("src/billing.rs", &[production], false),
            ("src/health.py", &[production], false),
            (
                "src/billing.rs",
                &[("charge", "TEST", outside, Some(TEST))],
                true,
            ),
            (
                "src/billing.rs",
                &[module, ("charge", "INTERNAL", inside, None)],
                true,
            ),
            (
                "src/billing.rs",
                &[module, production, ("charge", "TEST", inside, Some(TEST))],
                false,
            ),
            ("src/billing.rs", &[module, production], false),
            ("src/billing.rs", &[("charge", "TEST", None, None)], false),
            (
                "src/billing.rs",
                &[("charge", "INTERNAL", outside, Some("not json"))],
                false,
            ),
        ];
        for (path, symbols, expected) in cases {
            assert_eq!(is_test(path, symbols), expected, "{path}: {symbols:?}");
        }
    }

    #[test]
    fn a_test_file_is_known_by_its_name_in_any_language() {
        for path in [
            "tests/a.rs",
            "billing/tests.py",
            "tests.py",
            "billing/conftest.py",
            "billing/test_core.py",
            "src/billing/tests.rs",
            "src/core_test.cc",
            "web/core.test.mts",
            "web/core.spec.ts",
        ] {
            assert!(is_test_file(path), "{path}");
        }
        for path in [
            "src/test_mapping.rs",
            "src/latest.rs",
            "app/health.py",
            "app/contests.py",
            "src/lib.rs",
        ] {
            assert!(!is_test_file(path), "{path}");
        }
    }

    #[test]
    fn nothing_is_set_when_the_index_cannot_be_read() {
        let caller = |path: &str| StructuralCoupling {
            caller_symbol_name: "f".to_string(),
            callee_symbol_name: "g".to_string(),
            caller_file_path: PathBuf::from(path),
            caller_is_test: false,
        };
        let mut couplings = [caller("tests/a.rs"), caller("src/b.rs")];
        let empty = Connection::open_in_memory().unwrap();
        assert!(mark_test_callers(&empty, &mut couplings).is_err());
        assert!(couplings.iter().all(|c| !c.caller_is_test));
    }
}
