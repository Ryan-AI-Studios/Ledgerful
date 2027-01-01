//! Rust files that are compiled for tests only, as `a/support.rs` of
//! `#[cfg(test)] mod support;` in `a.rs` (0782).

use crate::index::languages::rust::symbols::cfg_attr_is_exact_test;
use crate::index::resolve::META_MOD_FILE;
use miette::{IntoDiagnostic, Result};
use rusqlite::Connection;

/// Whether `#[cfg(test)]` stands on the symbol of this metadata.
pub(crate) fn is_test_item(metadata: &serde_json::Value) -> bool {
    metadata["cfg"].as_str().is_some_and(cfg_attr_is_exact_test)
}

/// `#[cfg(test)] mod name;`, the only declaration of this name in its file and
/// without `#[path]`: `modFile` is then empty. Declarations of one name share
/// a row that has the attribute of the last and the `modFile` of all.
pub(crate) fn loads_test_file(metadata: &serde_json::Value) -> bool {
    is_test_item(metadata) && metadata[META_MOD_FILE] == ""
}

/// `#[cfg(test)] mod support;` in `a.rs` or `a/mod.rs` makes `a/support.rs`,
/// `a/support/mod.rs` and every file below `a/support/` code for tests only.
/// `modules(file, name)` tells of each declaration of the module `name` in
/// `file` whether it [`loads_test_file`].
pub(crate) fn only_for_tests(
    path: &str,
    mut modules: impl FnMut(&str, &str) -> Result<Vec<bool>>,
) -> Result<bool> {
    let Some(file) = path.strip_suffix(".rs") else {
        return Ok(false);
    };
    let mut module = file.strip_suffix("/mod").unwrap_or(file);
    while let Some((parent, name)) = module.rsplit_once('/') {
        let mut declared = Vec::new();
        // A module can be declared by the library and by the program.
        for file in [".rs", "/mod.rs", "/lib.rs", "/main.rs"] {
            declared.extend(modules(&format!("{parent}{file}"), name)?);
        }
        if !declared.is_empty() && declared.iter().all(|&loads| loads) {
            return Ok(true);
        }
        if parent.rsplit('/').next() == Some("src") {
            break;
        }
        module = parent;
    }
    Ok(false)
}

/// [`only_for_tests`] from the stored symbols.
pub(crate) fn is_only_for_tests(conn: &Connection, path: &str) -> Result<bool> {
    // Not a module inside an inline one, whose file lies elsewhere.
    let mut statement = conn
        .prepare_cached(
            "SELECT ps.metadata FROM project_symbols ps
             JOIN project_files pf ON ps.file_id = pf.id
             WHERE pf.file_path = ?1 AND ps.symbol_name = ?2 AND ps.symbol_kind = 'Module'
               AND (ps.qualified_name NOT LIKE '%::' || ps.symbol_name
                    OR ps.qualified_name LIKE 'crate::%')",
        )
        .into_diagnostic()?;
    only_for_tests(&path.replace('\\', "/"), |file, name| {
        let rows = statement
            .query_map([file, name], |row| row.get::<_, Option<String>>(0))
            .into_diagnostic()?;
        rows.map(|metadata| {
            let metadata: serde_json::Value = metadata
                .into_diagnostic()?
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default();
            Ok(loads_test_file(&metadata))
        })
        .collect()
    })
}
