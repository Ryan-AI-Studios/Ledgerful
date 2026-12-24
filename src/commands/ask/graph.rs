//! The two code graph lookups of `ask` (0744).
//!
//! Both return names and paths of this repository's own index. A query that
//! cannot run is an error, not an empty answer.

use std::collections::{BTreeMap, HashSet};

use cozo::{DataValue, ScriptMutability};
use miette::Result;
use rusqlite::Connection;

use crate::commands::ask::mix::{content_words, extract_identifier_candidates};
use crate::state::storage_cozo::CozoStorage;

/// Most call links one neighborhood lists, shared between the hits.
const KG_LINK_CAP: usize = 50;
/// Most question words the label lookup compares.
const KG_WORD_CAP: usize = 32;

/// A retrieved definition. The name alone does not identify it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KgHit {
    /// Path relative to the work root, with forward slashes.
    pub path: String,
    pub name: String,
    /// First line of the definition, when the preview found it.
    pub line: Option<usize>,
}

/// Direct callers and callees of the hits, or `None` when there are none.
///
/// Reads SQLite, not the Cozo graph: a Cozo symbol node is keyed by qualified
/// name alone, so equal names in two files are one node, and its edges include
/// unresolved calls. Only links resolved to a definite symbol are listed.
pub(crate) fn fetch_kg_neighborhood(
    conn: &Connection,
    hits: &[KgHit],
) -> rusqlite::Result<Option<String>> {
    let mut symbols: Vec<i64> = Vec::new();
    for hit in hits {
        for id in hit_symbols(conn, hit)? {
            if !symbols.contains(&id) {
                symbols.push(id);
            }
        }
    }

    let mut queues = Vec::with_capacity(symbols.len());
    for id in symbols {
        let mut links = symbol_links(conn, id, Side::Callers)?;
        links.extend(symbol_links(conn, id, Side::Callees)?);
        queues.push(links.into_iter());
    }

    // One link per symbol in turn, so one busy symbol cannot take the whole cap.
    let mut seen: HashSet<String> = HashSet::new();
    let mut lines: Vec<String> = Vec::new();
    let mut cut = false;
    'fill: loop {
        let mut advanced = false;
        for queue in &mut queues {
            let Some(link) = queue.find(|link| !seen.contains(link)) else {
                continue;
            };
            if lines.len() == KG_LINK_CAP {
                cut = true;
                break 'fill;
            }
            seen.insert(link.clone());
            lines.push(link);
            advanced = true;
        }
        if !advanced {
            break;
        }
    }

    if lines.is_empty() {
        return Ok(None);
    }
    let mut context = String::from("Knowledge Graph Relationships:\n");
    for line in lines {
        context.push_str(&line);
    }
    if cut {
        context.push_str(&format!(
            "(list cut at {KG_LINK_CAP} links; more links exist)\n"
        ));
    }
    Ok(Some(context))
}

/// Symbol ids of one hit. Several definitions of the name in the file are told
/// apart by the line; when the line picks none of them, the hit is left out.
fn hit_symbols(conn: &Connection, hit: &KgHit) -> rusqlite::Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached(
        r"SELECT ps.id, ps.line_start, ps.line_end
          FROM project_symbols ps
          JOIN project_files pf ON pf.id = ps.file_id
          WHERE replace(pf.file_path, '\', '/') = ?1
            AND ps.symbol_name = ?2
            AND pf.parse_status != 'DELETED'
          ORDER BY ps.line_start, ps.byte_start, ps.qualified_name, ps.symbol_kind, ps.id",
    )?;
    let rows = stmt
        .query_map(rusqlite::params![hit.path, hit.name], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let line = hit.line.and_then(|line| i64::try_from(line).ok());
    Ok(match line {
        Some(line) if rows.len() > 1 => rows
            .iter()
            .filter(|(_, start, end)| {
                start.is_some_and(|start| start <= line) && end.is_some_and(|end| line <= end)
            })
            .max_by_key(|(_, start, _)| *start)
            .map(|(id, _, _)| *id)
            .into_iter()
            .collect(),
        _ => rows.iter().map(|(id, _, _)| *id).collect(),
    })
}

#[derive(Debug, Clone, Copy)]
enum Side {
    Callers,
    Callees,
}

/// One formatted line per linked symbol, at most one more than the cap.
fn symbol_links(conn: &Connection, id: i64, side: Side) -> rusqlite::Result<Vec<String>> {
    // `own` is the side the hit is on; `far` orders the list.
    let (own, far, far_file) = match side {
        Side::Callers => ("d", "c", "cf"),
        Side::Callees => ("c", "d", "df"),
    };
    let sql = format!(
        "SELECT cf.file_path, c.qualified_name, df.file_path, d.qualified_name,
                MIN(IFNULL(e.evidence, '') LIKE 'scip:%')
         FROM structural_edges e
         JOIN project_symbols c ON c.id = e.caller_symbol_id
         JOIN project_files cf ON cf.id = c.file_id
         JOIN project_symbols d ON d.id = e.callee_symbol_id
         JOIN project_files df ON df.id = d.file_id
         WHERE {own}.id = ?1
           AND e.resolution_status = 'RESOLVED'
           AND cf.parse_status != 'DELETED'
           AND df.parse_status != 'DELETED'
         GROUP BY c.id, d.id
         ORDER BY {far_file}.file_path, {far}.qualified_name, {far}.line_start, {far}.id
         LIMIT ?2"
    );
    let limit = i64::try_from(KG_LINK_CAP + 1).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(rusqlite::params![id, limit], |row| {
        let caller_path: String = row.get(0)?;
        let caller: String = row.get(1)?;
        let callee_path: String = row.get(2)?;
        let callee: String = row.get(3)?;
        // A link known only from SCIP may be a use that is not a call.
        let relation = if row.get::<_, bool>(4)? {
            "references"
        } else {
            "calls"
        };
        Ok(format!(
            "- {}: {} {relation} {}: {}\n",
            one_line(&caller_path.replace('\\', "/")),
            one_line(&caller),
            one_line(&callee_path.replace('\\', "/")),
            one_line(&callee),
        ))
    })?;
    rows.collect()
}

/// A name from the repository must not start a line of its own.
fn one_line(value: &str) -> String {
    value.chars().filter(|c| !c.is_control()).collect()
}

/// Content words and identifiers of the question, lower case.
fn label_words(query: &str) -> Vec<String> {
    let mut words: Vec<String> = content_words(query)
        .into_iter()
        .chain(extract_identifier_candidates(query))
        .map(|word| word.to_lowercase())
        .collect();
    words.sort();
    words.dedup();
    words.truncate(KG_WORD_CAP);
    words
}

/// Graph nodes whose label holds words of the question, for a question that
/// retrieved nothing else. Nodes with more of the words come first.
pub(crate) fn fetch_kg_bm25(
    cozo: &CozoStorage,
    query: &str,
    limit: usize,
) -> Result<Option<String>> {
    let words = label_words(query);
    if words.is_empty() {
        return Ok(None);
    }
    // The words travel as a parameter, never as script text.
    let rows = words
        .into_iter()
        .map(|word| DataValue::List(Box::new(vec![DataValue::Str(word.into())])))
        .collect();
    let mut params = BTreeMap::new();
    params.insert("words".to_string(), DataValue::List(Box::new(rows)));
    let res = cozo.run_script_with_params(
        "words[w] <- $words
         ?[id, label, category, count(w)] := *node{id, label, category}, words[w],
             str_includes(lowercase(label), w)",
        params,
        ScriptMutability::Immutable,
    )?;

    let mut matches: Vec<(i64, &str, &str, &str)> = res
        .rows
        .iter()
        .filter_map(|row| match row.as_slice() {
            [
                DataValue::Str(id),
                DataValue::Str(label),
                DataValue::Str(category),
                DataValue::Num(cozo::Num::Int(count)),
            ] => Some((*count, category.as_str(), label.as_str(), id.as_str())),
            _ => None,
        })
        .collect();
    if matches.is_empty() {
        return Ok(None);
    }
    matches.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| (a.1, a.2, a.3).cmp(&(b.1, b.2, b.3)))
    });

    let mut context = String::from("Knowledge Graph (Text Search) Matches:\n");
    for (_, category, label, id) in matches.into_iter().take(limit) {
        context.push_str(&format!(
            "- [{}] {} ({})\n",
            one_line(category),
            one_line(label),
            one_line(id)
        ));
    }
    Ok(Some(context))
}

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use super::*;

    fn graph_db() -> Connection {
        let mut conn = Connection::open_in_memory().expect("sqlite");
        crate::state::migrations::get_migrations()
            .to_latest(&mut conn)
            .expect("migrations");
        conn
    }

    fn file(conn: &Connection, path: &str) -> i64 {
        conn.execute(
            "INSERT INTO project_files (file_path, language, last_indexed_at) VALUES (?1, 'Rust', 'now')",
            [path],
        )
        .expect("file");
        conn.last_insert_rowid()
    }

    fn symbol(conn: &Connection, file_id: i64, qualified: &str, start: i64) -> i64 {
        let name = qualified.rsplit('.').next().unwrap_or(qualified);
        conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at, line_start, line_end)
             VALUES (?1, ?2, ?3, 'Function', 'now', ?4, ?5)",
            rusqlite::params![file_id, qualified, name, start, start + 5],
        )
        .expect("symbol");
        conn.last_insert_rowid()
    }

    fn edge(conn: &Connection, caller: i64, callee: Option<i64>, status: &str) {
        conn.execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, unresolved_callee, resolution_status)
             SELECT c.id, c.file_id, d.id, d.file_id, CASE WHEN d.id IS NULL THEN 'ghost' END, ?3
             FROM project_symbols c LEFT JOIN project_symbols d ON d.id = ?2
             WHERE c.id = ?1",
            rusqlite::params![caller, callee, status],
        )
        .expect("edge");
    }

    fn hit(path: &str, name: &str, line: usize) -> KgHit {
        KgHit {
            path: path.to_string(),
            name: name.to_string(),
            line: Some(line),
        }
    }

    fn neighborhood(conn: &Connection, hits: &[KgHit]) -> String {
        fetch_kg_neighborhood(conn, hits)
            .expect("query")
            .expect("links")
    }

    #[test]
    fn neighborhood__equal_names_in_two_files__only_the_hit_file() {
        let conn = graph_db();
        let a = file(&conn, "src/a.rs");
        let b = file(&conn, "src/b.rs");
        let new_a = symbol(&conn, a, "new", 1);
        let new_b = symbol(&conn, b, "new", 1);
        let caller_a = symbol(&conn, a, "uses_a", 20);
        let caller_b = symbol(&conn, b, "uses_b", 20);
        let helper = symbol(&conn, b, "helper", 40);
        edge(&conn, caller_a, Some(new_a), "RESOLVED");
        edge(&conn, caller_b, Some(new_b), "RESOLVED");
        edge(&conn, new_a, Some(helper), "RESOLVED");
        // Neither of these is a fact.
        edge(&conn, new_a, None, "UNRESOLVED");
        edge(&conn, new_a, Some(caller_b), "AMBIGUOUS");

        assert_eq!(
            neighborhood(&conn, &[hit("src/a.rs", "new", 1)]),
            "Knowledge Graph Relationships:\n\
             - src/a.rs: uses_a calls src/a.rs: new\n\
             - src/a.rs: new calls src/b.rs: helper\n"
        );
    }

    #[test]
    fn neighborhood__equal_names_in_one_file__the_line_picks() {
        let conn = graph_db();
        let a = file(&conn, "src/a.rs");
        let foo = symbol(&conn, a, "Foo.new", 1);
        let bar = symbol(&conn, a, "Bar.new", 20);
        let one = symbol(&conn, a, "one", 40);
        let two = symbol(&conn, a, "two", 60);
        edge(&conn, foo, Some(one), "RESOLVED");
        edge(&conn, bar, Some(two), "RESOLVED");

        let context = neighborhood(&conn, &[hit("src/a.rs", "new", 20)]);
        assert!(context.contains("Bar.new calls src/a.rs: two"), "{context}");
        assert!(!context.contains("Foo.new"), "{context}");
        let none = fetch_kg_neighborhood(&conn, &[hit("src/a.rs", "new", 100)]).expect("query");
        assert_eq!(none, None);
    }

    #[test]
    fn neighborhood__cap__shared_between_hits_ordered_and_marked() {
        let conn = graph_db();
        let a = file(&conn, "src/a.rs");
        let busy = symbol(&conn, a, "busy", 1);
        let quiet = symbol(&conn, a, "quiet", 10);
        for i in (0..60).rev() {
            let callee = symbol(&conn, a, &format!("callee_{i:02}"), 100 + i * 10);
            edge(&conn, busy, Some(callee), "RESOLVED");
            // A second call site is not a second link.
            edge(&conn, busy, Some(callee), "RESOLVED");
        }
        let last = symbol(&conn, a, "zz_last", 2000);
        edge(&conn, quiet, Some(last), "RESOLVED");

        let hits = [hit("src/a.rs", "busy", 1), hit("src/a.rs", "quiet", 10)];
        let context = neighborhood(&conn, &hits);
        let links: Vec<&str> = context.lines().filter(|l| l.starts_with("- ")).collect();
        assert_eq!(links.len(), KG_LINK_CAP);
        assert!(links[0].ends_with("callee_00"), "{context}");
        assert!(links[1].ends_with("zz_last"), "{context}");
        assert!(links[2].ends_with("callee_01"), "{context}");
        assert!(context.ends_with("(list cut at 50 links; more links exist)\n"));
        assert_eq!(context, neighborhood(&conn, &hits));
    }

    #[test]
    fn neighborhood__query_cannot_run__is_an_error() {
        let conn = graph_db();
        conn.execute("DROP TABLE structural_edges", [])
            .expect("drop");
        let a = file(&conn, "src/a.rs");
        symbol(&conn, a, "new", 1);
        assert!(fetch_kg_neighborhood(&conn, &[hit("src/a.rs", "new", 1)]).is_err());
    }

    fn label_store() -> CozoStorage {
        let cozo = CozoStorage::new_in_memory().expect("cozo");
        cozo.run_script(
            "?[id, label, category, risk_score, metadata] <- [
                 ['n1', 'ConfigLoader', 'symbol', 0.0, {}],
                 ['n2', 'src/config/provenance.rs', 'file', 0.0, {}],
                 ['n3', 'unrelated', 'symbol', 0.0, {}]
             ]
             :put node {id => label, category, risk_score, metadata}",
        )
        .expect("nodes");
        cozo
    }

    #[test]
    fn word_lookup__more_matching_words_first_and_limited() {
        let cozo = label_store();
        let query = "how does the config provenance work?";
        let context = fetch_kg_bm25(&cozo, query, 10)
            .expect("query")
            .expect("matches");
        let both = context.find("provenance.rs").expect("two words");
        let one = context.find("ConfigLoader").expect("one word");
        assert!(both < one, "{context}");
        assert!(!context.contains("unrelated"), "{context}");

        let first = fetch_kg_bm25(&cozo, query, 1)
            .expect("query")
            .expect("matches");
        assert!(!first.contains("ConfigLoader"), "{first}");
    }

    #[test]
    fn word_lookup__quotes_backslashes_and_regex_characters_are_plain_text() {
        let cozo = label_store();
        let context = fetch_kg_bm25(&cozo, r#"config' \ "]} .*( :rm node {id}"#, 10)
            .expect("query")
            .expect("matches");
        assert!(context.contains("ConfigLoader"), "{context}");
        assert!(!context.contains("unrelated"), "{context}");
        assert_eq!(fetch_kg_bm25(&cozo, ".* ' \\", 10).expect("query"), None);
        assert_eq!(
            fetch_kg_bm25(&cozo, "zzzz-absent-label", 10).expect("query"),
            None
        );
    }

    #[test]
    fn word_lookup__query_cannot_run__is_an_error() {
        let bare = CozoStorage::new_in_memory_bare().expect("bare store");
        assert!(fetch_kg_bm25(&bare, "config", 5).is_err());
    }
}
