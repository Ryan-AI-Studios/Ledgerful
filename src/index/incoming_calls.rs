//! The calls into the files of a `watch` batch from files outside it (0763).
//!
//! Their callers are not read again, so the batch lets go of the callee before
//! it deletes the rows of its files, and links the call again afterwards.

use crate::index::call_facts::{BROUGHT_IN, FILE_READ, SCRIPT_MODULE};
use crate::index::call_graph::{INSERT_FILE_USE, VALUE_EVIDENCE};
use crate::index::module_exports::GIVEN_ITSELF;
use crate::index::resolve::{META_CALL_MODULE, META_CALL_PARAMS, META_CALL_SCOPE};
use crate::index::rows::find_file_id_by_exact_path;
use crate::platform::urn::symbol_urn;
use crate::state::graph_kinds::NodeKind;
use miette::{IntoDiagnostic, Result};
use rusqlite::{Connection, OptionalExtension};
use std::collections::{BTreeSet, HashSet};

/// The symbol that a file of the batch has in place of an old target, and
/// whether the file has another function of its name (a method has a `.`).
const FIND_TARGET: &str = "SELECT s.id, s.metadata, instr(s.qualified_name, '.') = 0 \
     AND EXISTS(SELECT 1 FROM project_symbols o \
                WHERE o.file_id = s.file_id AND o.symbol_name = s.symbol_name \
                  AND o.symbol_kind = s.symbol_kind AND o.id <> s.id \
                  AND instr(o.qualified_name, '.') = 0) \
     FROM project_symbols s \
     WHERE s.file_id = ?1 AND s.qualified_name = ?2 AND s.symbol_kind = ?3 AND s.symbol_name = ?4";

/// Whether the callee file `?2` is a script module now and the caller file `?1`
/// is none and is not given the name `?3`: only scripts that share their
/// functions through a page reach one another like this (0799).
const NO_LONGER_SHARED: &str = "SELECT \
     EXISTS(SELECT 1 FROM file_bindings WHERE file_id = ?2 AND bound_name = ?4) \
     AND EXISTS(SELECT 1 FROM file_bindings WHERE file_id = ?1 AND bound_name = ?5) \
     AND NOT EXISTS(SELECT 1 FROM file_bindings \
                    WHERE file_id = ?1 AND bound_name IN (?3, ?4, ?6 || ?3))";

/// The row of the file that says which function its module is (0814).
fn itself_row(conn: &Connection, file_id: i64) -> Result<Option<String>> {
    conn.prepare_cached(
        "SELECT source_path FROM file_bindings WHERE file_id = ?1 AND bound_name = ?2",
    )
    .into_diagnostic()?
    .query_row(rusqlite::params![file_id, GIVEN_ITSELF], |row| row.get(0))
    .optional()
    .into_diagnostic()
}

/// `row` when the function of these names is the module, or a method of it. Then the link
/// goes with a change of the row: the module can be another function now.
fn itself_of(
    row: &Option<String>,
    name: &str,
    qualified_name: &str,
    symbol_kind: &str,
) -> Option<String> {
    let line = row.as_deref()?;
    let mut parts = line.split('\t');
    let named = match (parts.next()?, parts.next()?) {
        // Also a method of it (0818).
        ("def" | "class", declared) => qualified_name
            .strip_prefix(declared)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.')),
        // A function written there is the only one of a script with a `.` in its
        // qualified name; `one::help` is inside another.
        _ => {
            (symbol_kind == "Function"
                && qualified_name.contains('.')
                && !qualified_name.contains("::"))
                || parts.next() == Some(name)
        }
    };
    named.then(|| line.to_string())
}

/// What a call is matched against besides the name (0762).
#[derive(PartialEq, Eq)]
struct CallFacts {
    scope: Option<String>,
    params: Option<String>,
    /// The inline modules around it (0806).
    module: Option<String>,
    /// Whether its file had another function of its name.
    had_namesake: bool,
}

/// The names that several functions of a file have, with their kind.
fn shared_names(conn: &Connection, file_id: i64) -> Result<HashSet<(String, String)>> {
    let mut read = conn
        .prepare_cached(
            "SELECT symbol_name, symbol_kind FROM project_symbols \
             WHERE file_id = ?1 AND instr(qualified_name, '.') = 0 \
             GROUP BY symbol_name, symbol_kind HAVING COUNT(*) > 1",
        )
        .into_diagnostic()?;
    let rows = read
        .query_map([file_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .into_diagnostic()?;
    rows.collect::<rusqlite::Result<_>>().into_diagnostic()
}

impl CallFacts {
    /// Whether `new` is what its name meant before. Functions of one name in
    /// several inline modules can swap their names when one is written or goes;
    /// one that always was the only one of its name can just have moved.
    fn still_named(&self, new: &Self, has_namesake: bool) -> bool {
        !(self.had_namesake || has_namesake) || self.module == new.module
    }

    /// Whether a call that matched `self` still matches `new`. A row that an
    /// older release wrote has no facts and proves no change.
    fn still_match(&self, new: &Self) -> bool {
        (self.scope.is_none() && self.params.is_none())
            || (self.params == new.params && self.still_in_sight(new))
    }

    /// The same for a function handed over by name, which has no arguments: a
    /// target that keeps its visibility or gets more of it is still meant.
    fn still_in_sight(&self, new: &Self) -> bool {
        // Nothing sees less than `private`, and only `pub` sees more than
        // `crate`.
        new.scope.is_none()
            || self.scope == new.scope
            || self.scope.as_deref() == Some("private")
            || (self.scope.is_some() && new.scope.as_deref() == Some("crate"))
    }
}

fn call_facts(metadata: Option<&str>) -> CallFacts {
    let value: Option<serde_json::Value> =
        metadata.and_then(|text| serde_json::from_str(text).ok());
    let fact = |key: &str| {
        value
            .as_ref()
            .and_then(|value| value.get(key))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    CallFacts {
        scope: fact(META_CALL_SCOPE),
        params: fact(META_CALL_PARAMS),
        module: fact(META_CALL_MODULE),
        had_namesake: false,
    }
}

/// The id of the symbol that [`FIND_TARGET`] finds, when a function of these
/// `facts` that was called, or handed over by name (`is_call`), is still it.
fn still_there(
    find: &mut rusqlite::Statement<'_>,
    target: (i64, &str, &str, &str),
    facts: &CallFacts,
    is_call: bool,
) -> Result<Option<i64>> {
    let (file_id, qualified_name, symbol_kind, symbol_name) = target;
    let found: Option<(i64, Option<String>, bool)> = find
        .query_row(
            rusqlite::params![file_id, qualified_name, symbol_kind, symbol_name],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .into_diagnostic()?;
    Ok(found
        .filter(|(_, metadata, has_namesake)| {
            let new = call_facts(metadata.as_deref());
            let matches = if is_call {
                facts.still_match(&new)
            } else {
                facts.still_in_sight(&new)
            };
            matches && facts.still_named(&new, *has_namesake)
        })
        .map(|(id, ..)| id))
}

pub(crate) struct IncomingCall {
    edge_id: i64,
    caller_file_id: i64,
    /// `name()` or `new name()`, which [`NO_LONGER_SHARED`] applies to.
    plain: bool,
    callee_file_id: i64,
    qualified_name: String,
    symbol_name: String,
    symbol_kind: String,
    facts: CallFacts,
    /// See [`itself_of`].
    itself: Option<String>,
    /// A function handed over by name (0797): its row goes with its target.
    value: bool,
    /// The graph store node of the caller.
    source: String,
    /// The graph store node of the callee.
    target: String,
}

/// Call it before the rows of `paths` are deleted: the calls keep their row,
/// without a callee until [`relink`].
pub(crate) fn let_go(conn: &Connection, paths: &[&str]) -> Result<Vec<IncomingCall>> {
    let mut batch = BTreeSet::new();
    for path in paths {
        if let Some(id) = find_file_id_by_exact_path(conn, path)? {
            batch.insert(id);
        }
    }

    // `CROSS JOIN` keeps the order: the edge index starts with the callee symbol.
    let mut read = conn
        .prepare(
            "SELECT e.id, e.caller_file_id, cf.file_path, cs.qualified_name, f.file_path, \
                    s.qualified_name, s.symbol_name, s.symbol_kind, s.metadata, e.evidence \
             FROM project_symbols s \
             CROSS JOIN structural_edges e ON e.callee_symbol_id = s.id \
             JOIN project_symbols cs ON cs.id = e.caller_symbol_id \
             JOIN project_files cf ON cf.id = e.caller_file_id \
             JOIN project_files f ON f.id = s.file_id \
             WHERE s.file_id = ?1 \
             ORDER BY e.id",
        )
        .into_diagnostic()?;
    let mut calls = Vec::new();
    for &file_id in &batch {
        let shared = shared_names(conn, file_id)?;
        let itself = itself_row(conn, file_id)?;
        let mut rows = read.query([file_id]).into_diagnostic()?;
        while let Some(row) = rows.next().into_diagnostic()? {
            // A caller in the batch is resolved again from its new text.
            let caller_file_id: i64 = row.get(1).into_diagnostic()?;
            if batch.contains(&caller_file_id) {
                continue;
            }
            let caller_path: String = row.get(2).into_diagnostic()?;
            let caller_name: String = row.get(3).into_diagnostic()?;
            let callee_path: String = row.get(4).into_diagnostic()?;
            let qualified_name: String = row.get(5).into_diagnostic()?;
            let metadata: Option<String> = row.get(8).into_diagnostic()?;
            let evidence: Option<String> = row.get(9).into_diagnostic()?;
            let symbol_name: String = row.get(6).into_diagnostic()?;
            let symbol_kind: String = row.get(7).into_diagnostic()?;
            let mut facts = call_facts(metadata.as_deref());
            facts.had_namesake = !qualified_name.contains('.')
                && shared.contains(&(symbol_name.clone(), symbol_kind.clone()));
            calls.push(IncomingCall {
                edge_id: row.get(0).into_diagnostic()?,
                caller_file_id,
                // A constructor is reached through its class, never shared by
                // its name (0822).
                plain: (symbol_name != "constructor" || !qualified_name.contains('.'))
                    && evidence.as_deref().is_some_and(|text| {
                        text.starts_with("call_expr:") || text.starts_with("new_expr:")
                    }),
                callee_file_id: file_id,
                source: symbol_urn(NodeKind::Symbol, &caller_path, &caller_name),
                target: symbol_urn(NodeKind::Symbol, &callee_path, &qualified_name),
                itself: itself_of(&itself, &symbol_name, &qualified_name, &symbol_kind),
                qualified_name,
                symbol_name,
                symbol_kind,
                facts,
                value: evidence.is_some_and(|text| text.starts_with(VALUE_EVIDENCE)),
            });
        }
    }

    let mut update = conn
        .prepare(
            "UPDATE structural_edges SET callee_symbol_id = NULL, callee_file_id = NULL \
             WHERE id = ?1",
        )
        .into_diagnostic()?;
    for call in &calls {
        update.execute([call.edge_id]).into_diagnostic()?;
    }
    Ok(calls)
}

/// A use by a file outside the batch of a function inside it (0798).
pub(crate) struct IncomingUse {
    file_id: i64,
    callee_file_id: i64,
    qualified_name: String,
    symbol_name: String,
    symbol_kind: String,
    facts: CallFacts,
    /// See [`itself_of`].
    itself: Option<String>,
    is_call: bool,
    line: i64,
    evidence: String,
}

/// [`let_go`] for the uses outside any function: their rows go now, and
/// [`relink_uses`] writes those whose target is still there.
pub(crate) fn let_go_uses(conn: &Connection, paths: &[&str]) -> Result<Vec<IncomingUse>> {
    let mut batch = BTreeSet::new();
    for path in paths {
        if let Some(id) = find_file_id_by_exact_path(conn, path)? {
            batch.insert(id);
        }
    }

    // `CROSS JOIN` keeps the order: from the symbols of the file to their uses.
    let mut read = conn
        .prepare(
            "SELECT u.file_id, s.qualified_name, s.symbol_name, s.symbol_kind, s.metadata, \
                    u.is_call, u.line, u.evidence \
             FROM project_symbols s \
             CROSS JOIN file_uses u ON u.callee_symbol_id = s.id \
             WHERE s.file_id = ?1 \
             ORDER BY u.id",
        )
        .into_diagnostic()?;
    let mut delete = conn
        .prepare(
            "DELETE FROM file_uses WHERE callee_symbol_id IN \
             (SELECT id FROM project_symbols WHERE file_id = ?1)",
        )
        .into_diagnostic()?;
    let mut uses = Vec::new();
    for &file_id in &batch {
        let shared = shared_names(conn, file_id)?;
        let itself = itself_row(conn, file_id)?;
        let mut rows = read.query([file_id]).into_diagnostic()?;
        while let Some(row) = rows.next().into_diagnostic()? {
            // A file in the batch is read again from its new text.
            let user: i64 = row.get(0).into_diagnostic()?;
            if batch.contains(&user) {
                continue;
            }
            let metadata: Option<String> = row.get(4).into_diagnostic()?;
            let qualified_name: String = row.get(1).into_diagnostic()?;
            let symbol_name: String = row.get(2).into_diagnostic()?;
            let symbol_kind: String = row.get(3).into_diagnostic()?;
            let mut facts = call_facts(metadata.as_deref());
            facts.had_namesake = !qualified_name.contains('.')
                && shared.contains(&(symbol_name.clone(), symbol_kind.clone()));
            uses.push(IncomingUse {
                file_id: user,
                callee_file_id: file_id,
                itself: itself_of(&itself, &symbol_name, &qualified_name, &symbol_kind),
                qualified_name,
                symbol_name,
                symbol_kind,
                facts,
                is_call: row.get(5).into_diagnostic()?,
                line: row.get(6).into_diagnostic()?,
                evidence: row.get(7).into_diagnostic()?,
            });
        }
        drop(rows);
        delete.execute([file_id]).into_diagnostic()?;
    }
    Ok(uses)
}

/// Call it after the new symbols of the batch are in. A use comes back when the
/// file still has its target as it was; otherwise it is gone, as in a build.
pub(crate) fn relink_uses(conn: &Connection, uses: &[IncomingUse]) -> Result<()> {
    let mut find = conn.prepare(FIND_TARGET).into_diagnostic()?;
    let mut insert = conn.prepare(INSERT_FILE_USE).into_diagnostic()?;
    for used in uses {
        let target = (
            used.callee_file_id,
            used.qualified_name.as_str(),
            used.symbol_kind.as_str(),
            used.symbol_name.as_str(),
        );
        if used.itself.is_some() && itself_row(conn, used.callee_file_id)? != used.itself {
            continue;
        }
        if let Some(symbol_id) = still_there(&mut find, target, &used.facts, used.is_call)? {
            insert
                .execute(rusqlite::params![
                    used.file_id,
                    symbol_id,
                    used.is_call,
                    used.line,
                    used.evidence
                ])
                .into_diagnostic()?;
        }
    }
    Ok(())
}

/// Call it after the new symbols of the batch are in. A call gets its callee
/// back when the file still has it as it was; otherwise it is unresolved, by
/// name, and a row of a function handed over by name is deleted. Returns the
/// `(source, target)` links that the graph store must drop.
pub(crate) fn relink(conn: &Connection, calls: &[IncomingCall]) -> Result<Vec<(String, String)>> {
    let mut find = conn.prepare(FIND_TARGET).into_diagnostic()?;
    let mut link = conn
        .prepare(
            "UPDATE structural_edges SET callee_symbol_id = ?2, callee_file_id = ?3 \
             WHERE id = ?1",
        )
        .into_diagnostic()?;
    // A graph build keeps `scip:` rows, so an unresolved one would stay for good.
    let mut unlink = conn
        .prepare(
            "UPDATE structural_edges SET unresolved_callee = ?2, resolution_status = 'UNRESOLVED', \
             evidence = CASE WHEN evidence LIKE 'scip:%' THEN 'watch:unlinked' ELSE evidence END \
             WHERE id = ?1",
        )
        .into_diagnostic()?;

    // A full build has no row for a name without a target.
    let mut delete = conn
        .prepare("DELETE FROM structural_edges WHERE id = ?1")
        .into_diagnostic()?;

    let mut no_longer_shared = conn.prepare(NO_LONGER_SHARED).into_diagnostic()?;

    let mut linked = HashSet::new();
    let mut unlinked = Vec::new();
    for call in calls {
        let other_module =
            call.itself.is_some() && itself_row(conn, call.callee_file_id)? != call.itself;
        let lost = call.plain
            && no_longer_shared
                .query_row(
                    rusqlite::params![
                        call.caller_file_id,
                        call.callee_file_id,
                        call.symbol_name,
                        SCRIPT_MODULE,
                        FILE_READ,
                        BROUGHT_IN
                    ],
                    |row| row.get::<_, bool>(0),
                )
                .into_diagnostic()?;
        let target = (
            call.callee_file_id,
            call.qualified_name.as_str(),
            call.symbol_kind.as_str(),
            call.symbol_name.as_str(),
        );
        let still = if lost || other_module {
            None
        } else {
            still_there(&mut find, target, &call.facts, !call.value)?
        };
        match still {
            Some(symbol_id) => {
                link.execute(rusqlite::params![
                    call.edge_id,
                    symbol_id,
                    call.callee_file_id
                ])
                .into_diagnostic()?;
                linked.insert((call.source.as_str(), call.target.as_str()));
            }
            None => {
                if call.value {
                    delete.execute([call.edge_id]).into_diagnostic()?;
                } else {
                    unlink
                        .execute(rusqlite::params![call.edge_id, call.symbol_name])
                        .into_diagnostic()?;
                }
                unlinked.push((call.source.as_str(), call.target.as_str()));
            }
        }
    }
    // Symbols of one qualified name and different kinds share a node.
    Ok(unlinked
        .into_iter()
        .filter(|pair| !linked.contains(pair))
        .map(|(source, target)| (source.to_string(), target.to_string()))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_fact_ends_the_match_and_a_missing_one_does_not() {
        let open = call_facts(Some(r#"{"callParams":"1"}"#));
        let private = call_facts(Some(r#"{"callParams":"1","callScope":"private"}"#));
        let two = call_facts(Some(r#"{"callParams":"2"}"#));
        assert!(open.still_match(&call_facts(Some(r#"{"callParams":"1"}"#))));
        assert!(!open.still_match(&private));
        assert!(!open.still_match(&two));
        // 0801: what was seen is still seen with more visibility.
        let scoped = |scope: &str| CallFacts {
            scope: Some(scope.to_string()),
            params: Some("1".to_string()),
            module: None,
            had_namesake: false,
        };
        assert!(private.still_match(&open));
        for (old, new) in [
            ("private", "super"),
            ("private", "crate"),
            ("super", "crate"),
        ] {
            assert!(scoped(old).still_match(&scoped(new)), "{old} -> {new}");
            assert!(!scoped(new).still_match(&scoped(old)), "{new} -> {old}");
        }
        assert!(scoped("in crate::a").still_in_sight(&scoped("crate")));
        assert!(!scoped("super").still_match(&scoped("in crate::a")));
        assert!(!private.still_match(&call_facts(Some(r#"{"callParams":"2"}"#))));
        assert!(call_facts(None).still_match(&private));
    }
}
