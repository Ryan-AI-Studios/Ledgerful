//! Routes whose handler is written in place (0857). No symbol is the handler, so
//! the calls in its text are compared with the names that the registration file
//! gives to edited functions and to their callers.

use super::{MatchCandidate, MatchKind, RouteRow, capped_evidence};
use crate::impact::enrichment::blast::{normalize_path, told_name};
use crate::impact::enrichment::removed_callers::REMOVED_EVIDENCE;
use crate::impact::packet::{BlastEdge, ChangedFile, ImpactPacket, SymbolChange, primary_changes};
use crate::index::call_graph::{LOADED_CALL, VALUE_EVIDENCE, stored_evidence};
use crate::index::languages::function_grammar;
use crate::index::resolve::{Family, file_family};
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, btree_map};
use std::path::Path;
use tree_sitter::{Node, Parser, Tree};

/// (file, name) of a symbol.
type Symbols = BTreeSet<(String, String)>;

/// For each registration file, the names it calls a target by, each with the
/// best match that such a call gives.
#[derive(Debug, Default)]
pub(super) struct InlineCalls {
    files: HashMap<String, BTreeMap<String, MatchCandidate>>,
}

/// Only a script handler has its text in the evidence of the route.
fn is_inline(route: &RouteRow) -> bool {
    route.handler_symbol_id.is_none()
        && route.handler_symbol_name.as_deref() == Some("anonymous")
        && file_family(&route.registration_file) == Some(Family::Script)
}

impl InlineCalls {
    /// One pass over the blast edges and one query of `file_uses`, whatever the
    /// number of routes.
    pub(super) fn load(
        conn: &Connection,
        routes: &[RouteRow],
        changes: &[ChangedFile],
        packet: Option<&ImpactPacket>,
        edges: &[BlastEdge],
    ) -> rusqlite::Result<Self> {
        let files: BTreeSet<&str> = routes
            .iter()
            .filter(|route| is_inline(route))
            .map(|route| route.registration_file.as_str())
            .collect();
        let mut calls = Self::default();
        if files.is_empty() {
            return Ok(calls);
        }
        let mut targets = edited_symbols(changes, packet);
        calls.add_edges(edges, &files, &mut targets);
        // Before the uses, so that an older index shows the target as removed too.
        if let Some(packet) = packet {
            calls.add_removed(&packet.change_basis.removed_imports, &files);
        }
        calls.add_uses(conn, &files, &targets)?;
        Ok(calls)
    }

    /// Takes the edges that lead to an edited function, hop by hop, and adds
    /// their callers to `targets`. A caller of an unchanged function of a
    /// changed file is in the blast radius too and is not taken.
    fn add_edges(&mut self, edges: &[BlastEdge], files: &BTreeSet<&str>, targets: &mut Symbols) {
        let hops: BTreeSet<u32> = edges.iter().map(|edge| edge.hop).collect();
        for hop in hops {
            let mut callers = Vec::new();
            for edge in edges.iter().filter(|edge| edge.hop == hop) {
                let callee = (normalize_path(&edge.to_file), edge.to_symbol.clone());
                if !edge.evidence.starts_with(REMOVED_EVIDENCE) && !targets.contains(&callee) {
                    continue;
                }
                let from = normalize_path(&edge.from_file);
                if files.contains(from.as_str()) {
                    let found = MatchCandidate::blast(MatchKind::InlineHandler, edge);
                    self.add(&from, &edge.evidence, found);
                }
                callers.push((from, edge.from_symbol.clone()));
            }
            targets.extend(callers);
        }
    }

    /// The imports of functions that are gone: no edge or use need be left.
    fn add_removed(&mut self, imports: &BTreeSet<(String, String)>, files: &BTreeSet<&str>) {
        for (file, written) in imports {
            if !files.contains(file.as_str()) {
                continue;
            }
            let evidence = format!("{REMOVED_EVIDENCE}call_expr:{written}()");
            let found = MatchCandidate {
                kind: MatchKind::InlineHandler,
                confidence_class: None,
                evidence: Some(capped_evidence(&evidence)),
                collapse_priority: 0,
            };
            self.add(file, &evidence, found);
        }
    }

    /// The uses outside functions. A store without the table has none.
    fn add_uses(
        &mut self,
        conn: &Connection,
        files: &BTreeSet<&str>,
        targets: &Symbols,
    ) -> rusqlite::Result<()> {
        let tables: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='file_uses'",
            [],
            |row| row.get(0),
        )?;
        if tables == 0 || targets.is_empty() {
            return Ok(());
        }
        let sql = format!(
            "SELECT user_file.file_path, u.evidence, {callee}, callee_file.file_path
             FROM file_uses u
             JOIN project_files user_file ON user_file.id = u.file_id
             JOIN project_symbols ps ON ps.id = u.callee_symbol_id
             JOIN project_files callee_file ON callee_file.id = ps.file_id
             WHERE u.file_id IN (SELECT handler_file_id FROM api_routes
                                 WHERE handler_symbol_id IS NULL
                                   AND handler_symbol_name = 'anonymous')
             ORDER BY user_file.file_path, u.callee_symbol_id",
            callee = told_name("ps"),
        );
        let mut statement = conn.prepare(&sql)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let file = normalize_path(&row.get::<_, String>(0)?);
            let evidence: String = row.get(1)?;
            let callee_file = normalize_path(&row.get::<_, String>(3)?);
            if !files.contains(file.as_str()) || !targets.contains(&(callee_file, row.get(2)?)) {
                continue;
            }
            let found = MatchCandidate {
                kind: MatchKind::InlineHandler,
                confidence_class: None,
                evidence: Some(capped_evidence(&evidence)),
                collapse_priority: 0,
            };
            self.add(&file, &evidence, found);
        }
        Ok(())
    }

    fn add(&mut self, file: &str, evidence: &str, found: MatchCandidate) {
        let Some(name) = called_name(file, evidence) else {
            return;
        };
        match self.files.entry(file.to_string()).or_default().entry(name) {
            btree_map::Entry::Vacant(slot) => {
                slot.insert(found);
            }
            btree_map::Entry::Occupied(mut slot) => {
                if found.collapse_priority > slot.get().collapse_priority {
                    slot.insert(found);
                }
            }
        }
    }

    /// The match of an inline handler that calls one of the names of its file.
    pub(super) fn match_route(&self, route: &RouteRow) -> Option<MatchCandidate> {
        if !is_inline(route) {
            return None;
        }
        let names = self.files.get(&route.registration_file)?;
        let called = handler_calls(&route.registration_file, route.evidence.as_deref()?);
        let mut best: Option<&MatchCandidate> = None;
        for (name, found) in names {
            if called.contains(name)
                && best.is_none_or(|b| found.collapse_priority > b.collapse_priority)
            {
                best = Some(found);
            }
        }
        best.cloned()
    }
}

/// The symbols that were edited or removed. With no comparison, every symbol of
/// a changed file counts.
fn edited_symbols(changes: &[ChangedFile], packet: Option<&ImpactPacket>) -> Symbols {
    let changes = match packet {
        Some(_) => primary_changes(changes),
        None => changes.iter().collect(),
    };
    let mut edited = Symbols::new();
    for change in changes {
        let now = change.symbols.iter().flatten().filter(|symbol| {
            symbol.is_indexed()
                && packet.and_then(|p| p.symbol_change(change, symbol))
                    != Some(SymbolChange::Unchanged)
        });
        let gone = packet
            .and_then(|p| p.symbol_comparison(change))
            .into_iter()
            .flat_map(|c| c.removed_callables.iter().chain(&c.moved_callables));
        let names: Vec<&String> = now.chain(gone).map(|symbol| &symbol.name).collect();
        // The index can still know a renamed file by its old path.
        for path in std::iter::once(&change.path).chain(&change.old_path) {
            let path = normalize_path(&path.to_string_lossy());
            edited.extend(names.iter().map(|name| (path.clone(), (*name).clone())));
        }
    }
    edited
}

/// `text` in the grammar of the script file `path`.
fn parse(path: &str, text: &str) -> Option<Tree> {
    let (language, _) = function_grammar(Path::new(path))?;
    let mut parser = Parser::new();
    parser.set_language(&language).ok()?;
    crate::index::syntax_tree::parse(&mut parser, text).ok()
}

/// The calls in `root` and below, outer ones first.
fn calls_in(root: Node<'_>) -> Vec<Node<'_>> {
    let mut calls = Vec::new();
    let mut cursor = root.walk();
    // Without recursion: a tree can nest deeper than the stack.
    let mut nodes = vec![root];
    while let Some(node) = nodes.pop() {
        if node.kind() == "call_expression" {
            calls.push(node);
        }
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        nodes.extend(children.into_iter().rev());
    }
    calls
}

/// What a call calls, as written but for white space: `greet`, `u.greet`.
fn callee_text(call: Node<'_>, text: &str) -> Option<String> {
    let callee = call.child_by_field_name("function")?;
    let written = callee.utf8_text(text.as_bytes()).ok()?;
    Some(written.split_whitespace().collect())
}

/// The name that the evidence of a use or a call edge has for its target.
/// `None` for evidence that holds no call or name, such as that of a tag.
fn called_name(file: &str, evidence: &str) -> Option<String> {
    let evidence = evidence.strip_prefix(REMOVED_EVIDENCE).unwrap_or(evidence);
    let evidence = stored_evidence(evidence);
    if evidence.starts_with(LOADED_CALL) {
        return None;
    }
    if let Some(name) = evidence.strip_prefix(VALUE_EVIDENCE) {
        return Some(name.to_string());
    }
    let call = evidence
        .strip_prefix("call_expr:")
        .or_else(|| evidence.strip_prefix("method_call:"))?;
    let tree = parse(file, call)?;
    let outer = calls_in(tree.root_node()).into_iter().next()?;
    callee_text(outer, call)
}

/// What the handler calls. `evidence` is the registration as written, such as
/// `app.get("/x", <handler>)`: the handler is its last argument.
fn handler_calls(file: &str, evidence: &str) -> HashSet<String> {
    let Some(tree) = parse(file, evidence) else {
        return HashSet::new();
    };
    let Some(arguments) = calls_in(tree.root_node())
        .first()
        .and_then(|registration| registration.child_by_field_name("arguments"))
    else {
        return HashSet::new();
    };
    let mut cursor = arguments.walk();
    let handler = arguments
        .named_children(&mut cursor)
        .filter(|node| node.kind() != "comment")
        .last();
    handler
        .map(calls_in)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|call| callee_text(call, evidence))
        .collect()
}
