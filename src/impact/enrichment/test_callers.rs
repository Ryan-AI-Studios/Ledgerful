//! Which callers of edited code are tests (0782).

use crate::impact::packet::StructuralCoupling;
use crate::impact::path_class::normalize_path;
use crate::index::languages::rust::symbols::cfg_attr_is_exact_test;
use crate::index::resolve::is_callable_kind;
use crate::index::test_mapping::is_test_path;
use miette::{IntoDiagnostic, Result};
use rusqlite::Connection;
use std::collections::HashMap;

struct Row {
    name: String,
    kind: String,
    start: Option<i64>,
    end: Option<i64>,
    /// The parser saw a test attribute on it.
    marked: bool,
    /// `#[cfg(test)]` stands on it, such as on a test module.
    test_only: bool,
}

/// The rows of each file that was asked for.
struct Rows<'a> {
    conn: &'a Connection,
    files: HashMap<String, Vec<Row>>,
}

/// Sets `caller_is_test` for a caller in a test file, a function with a test
/// attribute, and any function inside an item or a module file that is compiled
/// for tests only. Of several functions with the name of the caller in its file,
/// all must be so.
///
/// Not from `entrypoint_kind`: it goes by the bare name, so `charge` can have it
/// from a test `charge` of the same file, and `test_connection` from its name.
/// Nothing is set when the index cannot be read.
pub(crate) fn mark_test_callers(
    conn: &Connection,
    couplings: &mut [StructuralCoupling],
) -> Result<()> {
    let mut rows = Rows {
        conn,
        files: HashMap::new(),
    };
    let mut flags = Vec::with_capacity(couplings.len());
    for coupling in couplings.iter() {
        let path = normalize_path(&coupling.caller_file_path.to_string_lossy());
        flags.push(
            is_test_file(&path)
                || rows.all_for_tests(&path, &coupling.caller_symbol_name, is_callable_kind)?
                || rows.in_test_module_file(&path)?,
        );
    }
    for (coupling, is_test) in couplings.iter_mut().zip(flags) {
        coupling.caller_is_test = is_test;
    }
    Ok(())
}

impl Rows<'_> {
    fn of(&mut self, path: &str) -> Result<&[Row]> {
        if !self.files.contains_key(path) {
            let rows = rows_of(self.conn, path)?;
            self.files.insert(path.to_string(), rows);
        }
        Ok(&self.files[path])
    }

    /// The file has symbols of this name and kind, and all are for tests only.
    fn all_for_tests(&mut self, path: &str, name: &str, kind: fn(&str) -> bool) -> Result<bool> {
        let rows = self.of(path)?;
        let mut named = rows
            .iter()
            .filter(|row| row.name == name && kind(&row.kind))
            .peekable();
        Ok(named.peek().is_some() && named.all(|row| row.marked || in_test_item(row, rows)))
    }

    /// `#[cfg(test)] mod support;` in `a.rs` or `a/mod.rs` makes `a/support.rs`,
    /// `a/support/mod.rs` and every file below `a/support/` code for tests only.
    fn in_test_module_file(&mut self, path: &str) -> Result<bool> {
        let Some(file) = path.strip_suffix(".rs") else {
            return Ok(false);
        };
        let mut module = file.strip_suffix("/mod").unwrap_or(file);
        while let Some((parent, name)) = module.rsplit_once('/') {
            let mut declared = 0;
            let mut for_tests = 0;
            // A module can be declared by the library and by the program.
            for file in [".rs", "/mod.rs", "/lib.rs", "/main.rs"] {
                let file = format!("{parent}{file}");
                let is_module: fn(&str) -> bool = |kind| kind == "Module";
                if self
                    .of(&file)?
                    .iter()
                    .any(|row| row.name == name && is_module(&row.kind))
                {
                    declared += 1;
                    for_tests += usize::from(self.all_for_tests(&file, name, is_module)?);
                }
            }
            if declared > 0 && declared == for_tests {
                return Ok(true);
            }
            module = parent;
        }
        Ok(false)
    }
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
            "SELECT ps.symbol_name, ps.byte_start, ps.byte_end, ps.metadata, ps.symbol_kind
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
                kind: row.get(4)?,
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

    /// (name, kind, entry point kind, bytes, metadata)
    type Symbol<'a> = (
        &'a str,
        &'a str,
        &'a str,
        Option<(i64, i64)>,
        Option<&'a str>,
    );

    fn is_test(path: &str, files: &[(&str, &[Symbol<'_>])]) -> bool {
        let conn = database();
        for (path, symbols) in files {
            conn.execute(
                "INSERT INTO project_files (file_path, parse_status, last_indexed_at)
                 VALUES (?1, 'OK', '2026-01-01T00:00:00Z')",
                [path],
            )
            .unwrap();
            let file = conn.last_insert_rowid();
            for (n, (name, kind, entry, bytes, metadata)) in symbols.iter().enumerate() {
                conn.execute(
                    "INSERT INTO project_symbols (file_id, qualified_name, symbol_name,
                         symbol_kind, entrypoint_kind, byte_start, byte_end, metadata,
                         last_indexed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, '2026-01-01T00:00:00Z')",
                    rusqlite::params![
                        file,
                        format!("{n}.{name}"),
                        name,
                        kind,
                        entry,
                        bytes.map(|b| b.0),
                        bytes.map(|b| b.1),
                        metadata
                    ],
                )
                .unwrap();
            }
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

    const INSIDE: Option<(i64, i64)> = Some((120, 150));
    const OUTSIDE: Option<(i64, i64)> = Some((0, 50));
    const TEST_MODULE: Symbol<'static> = (
        "tests",
        "Module",
        "INTERNAL",
        Some((100, 200)),
        Some(TEST_ITEM),
    );

    fn charge(
        entry: &'static str,
        bytes: Option<(i64, i64)>,
        metadata: Option<&'static str>,
    ) -> Symbol<'static> {
        ("charge", "Function", entry, bytes, metadata)
    }

    #[test]
    fn a_test_is_known_by_its_file_its_attribute_or_the_item_around_it() {
        // The index can take this kind from a test of the same name.
        let production = charge("TEST", OUTSIDE, None);
        let test = charge("TEST", INSIDE, Some(TEST));
        let helper = charge("INTERNAL", INSIDE, None);
        let cases: [(&str, &[Symbol<'_>], bool); 14] = [
            ("tests/billing.rs", &[], true),
            ("billing/tests.py", &[production], true),
            ("src/billing.rs", &[], false),
            (
                "src/billing.rs",
                &[charge("INTERNAL", OUTSIDE, None)],
                false,
            ),
            ("src/billing.rs", &[production], false),
            ("src/health.py", &[production], false),
            (
                "src/billing.rs",
                &[charge("TEST", OUTSIDE, Some(TEST))],
                true,
            ),
            ("src/billing.rs", &[TEST_MODULE, helper], true),
            ("src/billing.rs", &[TEST_MODULE, test], true),
            ("src/billing.rs", &[TEST_MODULE, production, test], false),
            ("src/billing.rs", &[TEST_MODULE, production], false),
            ("src/billing.rs", &[charge("TEST", None, None)], false),
            (
                "src/billing.rs",
                &[charge("TEST", None, Some(TEST_ITEM))],
                true,
            ),
            (
                "src/billing.rs",
                &[
                    TEST_MODULE,
                    test,
                    ("charge", "Module", "INTERNAL", OUTSIDE, None),
                ],
                true,
            ),
        ];
        for (path, symbols, expected) in cases {
            assert_eq!(
                is_test(path, &[(path, symbols)]),
                expected,
                "{path}: {symbols:?}"
            );
        }
        let broken: &[Symbol<'_>] = &[charge("INTERNAL", OUTSIDE, Some("not json"))];
        assert!(!is_test("src/billing.rs", &[("src/billing.rs", broken)]));
    }

    #[test]
    fn a_module_file_is_for_tests_when_its_declaration_is() {
        let code: &[Symbol<'_>] = &[charge("INTERNAL", OUTSIDE, None)];
        let declared = |bytes, metadata| ("support", "Module", "INTERNAL", bytes, metadata);
        let for_tests = declared(OUTSIDE, Some(TEST_ITEM));
        let plain = declared(OUTSIDE, None);
        let in_test_module = declared(INSIDE, None);
        let function = ("support", "Function", "INTERNAL", OUTSIDE, Some(TEST_ITEM));
        // Every place of the module file with every file that can declare it.
        for (file, declaring) in [
            ("src/a/support.rs", "src/a.rs"),
            ("src/a/support.rs", "src/a/mod.rs"),
            ("src/a/support/mod.rs", "src/a.rs"),
            ("src/a/support/mod.rs", "src/a/mod.rs"),
            ("src/a/support/deep/fixture.rs", "src/a/mod.rs"),
            ("src/support.rs", "src/lib.rs"),
            ("src/support.rs", "src/main.rs"),
            ("crates/b/src/support/mod.rs", "crates/b/src/lib.rs"),
        ] {
            let told = |rows: &[Symbol<'_>]| is_test(file, &[(file, code), (declaring, rows)]);
            assert!(told(&[for_tests]), "{file} by {declaring}");
            assert!(
                told(&[TEST_MODULE, in_test_module]),
                "{file} by {declaring}"
            );
            assert!(!told(&[plain]), "{file} by {declaring}");
            assert!(!told(&[function]), "{file} by {declaring}");
            assert!(!told(&[]), "{file} by {declaring}");
        }
        // Declared for tests somewhere else, or by the library only.
        for (file, others) in [
            ("src/b/support.rs", vec![("src/a.rs", for_tests)]),
            ("src/supports.rs", vec![("src/lib.rs", for_tests)]),
            (
                "src/support.rs",
                vec![("src/lib.rs", for_tests), ("src/main.rs", plain)],
            ),
        ] {
            let rows: Vec<[Symbol<'_>; 1]> = others.iter().map(|(_, row)| [*row]).collect();
            let mut files: Vec<(&str, &[Symbol<'_>])> = vec![(file, code)];
            files.extend(
                others
                    .iter()
                    .zip(&rows)
                    .map(|((path, _), row)| (*path, &row[..])),
            );
            assert!(!is_test(file, &files), "{file}");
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
