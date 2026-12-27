//! The documents that `index --export-docs` writes (0738).
//!
//! All of them are built from the SQLite index. Rows are joined by id, never by
//! name, and the same index gives the same bytes.

use crate::index::call_graph::{CallGraphState, call_graph_state};
use crate::index::test_mapping::is_test_path;
use camino::{Utf8Path, Utf8PathBuf};
use miette::{IntoDiagnostic, Result, miette};
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet};

/// A diagram with more edges than this is not readable.
const MAX_DIAGRAM_EDGES: usize = 100;

struct Document {
    name: &'static str,
    title: &'static str,
    /// Lists calls, so it needs a complete call graph.
    needs_calls: bool,
    body: fn(&Connection) -> Result<String>,
}

const DOCUMENTS: &[Document] = &[
    Document {
        name: "module_map",
        title: "Module Map",
        needs_calls: true,
        body: module_map,
    },
    Document {
        name: "module_summary",
        title: "Module Summary",
        needs_calls: true,
        body: module_summary,
    },
    Document {
        name: "dependency_graph",
        title: "Dependency Graph",
        needs_calls: true,
        body: dependency_graph,
    },
    Document {
        name: "symbol_index",
        title: "Symbol Index",
        needs_calls: false,
        body: symbol_index,
    },
    Document {
        name: "ci_pipeline_map",
        title: "CI Pipeline Map",
        needs_calls: false,
        body: ci_pipeline_map,
    },
];

/// Edges `(from, to)` with their weight.
type Edges = BTreeMap<(String, String), u64>;

/// The documents named by a comma-separated `--doc-type` value, or all of them.
pub fn select(filter: Option<&str>) -> Result<Vec<&'static str>> {
    let all: Vec<&'static str> = DOCUMENTS.iter().map(|document| document.name).collect();
    let Some(filter) = filter else {
        return Ok(all);
    };
    let mut wanted = BTreeSet::new();
    for name in filter.split(',').map(str::trim) {
        let Some(known) = all.iter().find(|known| **known == name) else {
            return Err(miette!(
                "Unknown document type '{name}'. The document types are: {}",
                all.join(", ")
            ));
        };
        wanted.insert(*known);
    }
    Ok(all
        .into_iter()
        .filter(|name| wanted.contains(name))
        .collect())
}

/// Write the named documents into `output_dir`, which must exist.
pub fn export(
    conn: &Connection,
    output_dir: &Utf8Path,
    names: &[&str],
) -> Result<Vec<Utf8PathBuf>> {
    let has_files: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM project_files WHERE parse_status <> 'DELETED')",
            [],
            |row| row.get(0),
        )
        .into_diagnostic()?;
    let graph_complete = call_graph_state(conn)? == CallGraphState::Complete;

    let mut paths = Vec::new();
    for document in DOCUMENTS.iter().filter(|d| names.contains(&d.name)) {
        let body = if !has_files {
            "The index holds no files. Run `ledgerful index --full` to fill it.\n".to_string()
        } else if document.needs_calls && !graph_complete {
            "The call graph is not complete, so no dependencies are listed. \
             Run `ledgerful index --incremental` to build it.\n"
                .to_string()
        } else {
            (document.body)(conn)?
        };
        let path = output_dir.join(format!("{}.md", document.name));
        write_atomic(&path, &format!("# {}\n\n{body}", document.title))?;
        paths.push(path);
    }
    Ok(paths)
}

/// Write through a sibling file, so that a stopped run leaves no half document.
fn write_atomic(path: &Utf8Path, content: &str) -> Result<()> {
    let temporary = path.with_extension("md.tmp");
    let written = std::fs::write(&temporary, content).and_then(|()| {
        std::fs::rename(&temporary, path).inspect_err(|_| {
            // The write error is the one to report.
            let _ = std::fs::remove_file(&temporary);
        })
    });
    written.map_err(|error| miette!("Failed to write {path}: {error}"))
}

fn repository_path(path: String) -> String {
    path.replace('\\', "/")
}

/// The directory of a repository path, `.` for the root.
fn module_of(path: &str) -> &str {
    path.rsplit_once('/')
        .map_or(".", |(directory, _)| directory)
}

/// Calls from a symbol of one file to a symbol of another file.
fn file_dependencies(conn: &Connection) -> Result<Edges> {
    let mut statement = conn
        .prepare(
            "SELECT a.file_path, b.file_path, COUNT(*) FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             JOIN project_files a ON a.id = s.file_id \
             JOIN project_symbols t ON t.id = e.callee_symbol_id \
             JOIN project_files b ON b.id = t.file_id \
             WHERE a.id <> b.id AND a.parse_status <> 'DELETED' \
             AND b.parse_status <> 'DELETED' \
             GROUP BY a.id, b.id",
        )
        .into_diagnostic()?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .into_diagnostic()?;
    let mut edges = Edges::new();
    for row in rows {
        let (from, to, calls) = row.into_diagnostic()?;
        *edges
            .entry((repository_path(from), repository_path(to)))
            .or_default() += calls.unsigned_abs();
    }
    Ok(edges)
}

/// File dependencies added up by directory, without those inside one directory.
fn module_dependencies<'a>(files: impl Iterator<Item = (&'a (String, String), &'a u64)>) -> Edges {
    let mut modules = Edges::new();
    for ((from, to), calls) in files {
        let (from, to) = (module_of(from), module_of(to));
        if from != to {
            *modules
                .entry((from.to_string(), to.to_string()))
                .or_default() += calls;
        }
    }
    modules
}

fn from_product_code(edges: &Edges) -> impl Iterator<Item = (&(String, String), &u64)> {
    edges.iter().filter(|((from, _), _)| !is_test_path(from))
}

/// `text` in a table cell, so that Markdown shows it as it is. A `_` between
/// two letters or digits means nothing there and stays readable; the ones of
/// `__init__` would turn into bold text.
fn cell(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    let mut before = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let in_word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        match c {
            '\n' | '\r' => escaped.push(' '),
            '_' if in_word(before) && in_word(chars.peek().copied()) => escaped.push(c),
            '|' | '`' | '\\' | '<' | '_' | '*' | '~' | '[' | '&' => {
                escaped.push('\\');
                escaped.push(c);
            }
            _ => escaped.push(c),
        }
        before = Some(c);
    }
    escaped
}

fn table<const N: usize>(header: [&str; N], rows: impl Iterator<Item = [String; N]>) -> String {
    let mut out = format!("| {} |\n|{}\n", header.join(" | "), "---|".repeat(N));
    for row in rows {
        let cells: Vec<String> = row.iter().map(|value| cell(value)).collect();
        out.push_str(&format!("| {} |\n", cells.join(" | ")));
    }
    out
}

fn label(text: &str) -> String {
    text.replace('#', "#35;")
        .replace('"', "#quot;")
        .replace('`', "#96;")
        .replace(['\n', '\r'], " ")
}

/// A Mermaid flowchart of `edges`, in the given order.
fn flowchart<'a>(edges: impl Iterator<Item = (&'a str, &'a str, Option<u64>)>) -> String {
    let mut ids: BTreeMap<&str, usize> = BTreeMap::new();
    let mut nodes = String::new();
    let mut links = String::new();
    for (from, to, weight) in edges {
        let [from, to] = [from, to].map(|name| {
            let next = ids.len() + 1;
            *ids.entry(name).or_insert_with(|| {
                nodes.push_str(&format!("    n{next}[\"{}\"]\n", label(name)));
                next
            })
        });
        let weight = weight.map_or_else(String::new, |calls| format!("|{calls}|"));
        links.push_str(&format!("    n{from} -->{weight} n{to}\n"));
    }
    format!("```mermaid\nflowchart LR\n{nodes}{links}```\n")
}

/// The strongest dependencies of product code as a diagram, with what is left out.
fn dependency_diagram(shown_from: Edges, in_all: usize) -> String {
    let mut strongest: Vec<_> = shown_from.iter().collect();
    // Stable sort: equal counts keep the order of the names.
    strongest.sort_by_key(|&(_, calls)| std::cmp::Reverse(*calls));
    strongest.truncate(MAX_DIAGRAM_EDGES);
    if strongest.is_empty() {
        return format!(
            "No diagram: all {in_all} dependencies in the table come from test files.\n"
        );
    }
    let text = format!(
        "The diagram leaves out calls made from test files and shows at most \
         {MAX_DIAGRAM_EDGES} dependencies, those with the most calls: {} here, {in_all} in \
         the table. The numbers count calls.\n",
        strongest.len()
    );
    let chart = flowchart(
        strongest
            .iter()
            .map(|((from, to), calls)| (from.as_str(), to.as_str(), Some(**calls))),
    );
    format!("{text}\n{chart}")
}

const CALLS_NOTE: &str = "Targets are matched by name and path, so a link can be wrong; \
     calls whose target is not known are not included. A function handed over by name counts \
     as a call.";

fn dependency_table(edges: &Edges) -> String {
    table(
        ["From", "To", "Calls"],
        edges
            .iter()
            .map(|((from, to), calls)| [from.clone(), to.clone(), calls.to_string()]),
    )
}

fn module_map(conn: &Connection) -> Result<String> {
    let files = file_dependencies(conn)?;
    let modules = module_dependencies(files.iter());
    if modules.is_empty() {
        return Ok(format!(
            "The index holds no calls from one directory to another. {CALLS_NOTE}\n"
        ));
    }
    let diagram = dependency_diagram(
        module_dependencies(from_product_code(&files)),
        modules.len(),
    );
    Ok(format!(
        "Calls from one directory to another (`.` is the repository root). {CALLS_NOTE}\n\n\
         {diagram}\n## All dependencies\n\n{}",
        dependency_table(&modules)
    ))
}

fn dependency_graph(conn: &Connection) -> Result<String> {
    let files = file_dependencies(conn)?;
    if files.is_empty() {
        return Ok(format!(
            "The index holds no calls from one file to another. {CALLS_NOTE}\n"
        ));
    }
    let product = from_product_code(&files)
        .map(|(edge, calls)| (edge.clone(), *calls))
        .collect();
    Ok(format!(
        "Calls from one file to another. {CALLS_NOTE}\n\n{}\n## All dependencies\n\n{}",
        dependency_diagram(product, files.len()),
        dependency_table(&files)
    ))
}

fn module_summary(conn: &Connection) -> Result<String> {
    let mut statement = conn
        .prepare("SELECT file_path FROM project_files WHERE parse_status <> 'DELETED'")
        .into_diagnostic()?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .into_diagnostic()?;
    let mut paths = BTreeSet::new();
    for row in rows {
        paths.insert(repository_path(row.into_diagnostic()?));
    }
    let mut files: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for path in &paths {
        files.entry(module_of(path)).or_default().push(path);
    }

    // Per directory: how many directories it calls, and how many call it.
    let mut links: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for (from, to) in module_dependencies(file_dependencies(conn)?.iter()).into_keys() {
        links.entry(from).or_default().0 += 1;
        links.entry(to).or_default().1 += 1;
    }

    let overview = table(
        ["Module", "Files", "Calls into", "Called from"],
        files.iter().map(|(module, members)| {
            let (into, from) = links.get(*module).copied().unwrap_or_default();
            [
                (*module).to_string(),
                members.len().to_string(),
                into.to_string(),
                from.to_string(),
            ]
        }),
    );
    let members = table(
        ["Module", "File"],
        files.iter().flat_map(|(module, members)| {
            members
                .iter()
                .map(move |file| [(*module).to_string(), (*file).to_string()])
        }),
    );
    Ok(format!(
        "A module is a directory (`.` is the repository root). `Calls into` and `Called from` \
         count other modules. {CALLS_NOTE}\n\n{overview}\n## Files\n\n{members}"
    ))
}

fn symbol_index(conn: &Connection) -> Result<String> {
    let mut statement = conn
        .prepare(
            "SELECT f.file_path, s.line_start, s.qualified_name, s.symbol_kind, s.is_public \
             FROM project_symbols s JOIN project_files f ON f.id = s.file_id \
             WHERE f.parse_status <> 'DELETED'",
        )
        .into_diagnostic()?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                repository_path(row.get(0)?),
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<bool>>(4)?,
            ))
        })
        .into_diagnostic()?;
    let mut symbols = Vec::new();
    for row in rows {
        symbols.push(row.into_diagnostic()?);
    }
    if symbols.is_empty() {
        return Ok("The index holds no symbols.\n".to_string());
    }
    symbols.sort();
    let count = symbols.len();
    let listing = table(
        ["File", "Line", "Symbol", "Kind", "Public"],
        symbols.into_iter().map(|(file, line, name, kind, public)| {
            [
                file,
                line.map_or_else(String::new, |line| line.to_string()),
                name,
                kind,
                if public == Some(true) { "yes" } else { "no" }.to_string(),
            ]
        }),
    );
    Ok(format!("{count} symbols.\n\n{listing}"))
}

fn ci_pipeline_map(conn: &Connection) -> Result<String> {
    let mut statement = conn
        .prepare(
            "SELECT f.file_path, g.workflow_name, g.job_name, g.trigger, g.needs \
             FROM ci_gates g JOIN project_files f ON f.id = g.ci_file_id \
             WHERE f.parse_status <> 'DELETED'",
        )
        .into_diagnostic()?;
    let rows = statement
        .query_map([], |row| {
            Ok([
                repository_path(row.get(0)?),
                row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                row.get::<_, Option<String>>(4)?.unwrap_or_default(),
            ])
        })
        .into_diagnostic()?;
    let mut jobs = BTreeSet::new();
    for row in rows {
        jobs.insert(row.into_diagnostic()?);
    }
    if jobs.is_empty() {
        return Ok("The index holds no CI jobs.\n".to_string());
    }

    // A needed job is one of the same file: two workflows can use one job name.
    let mut needs = BTreeSet::new();
    for [file, _, job, _, needed] in &jobs {
        for needed in needed.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            needs.insert((format!("{file}: {needed}"), format!("{file}: {job}")));
        }
    }
    let diagram = if needs.is_empty() {
        "No job waits for another job.\n".to_string()
    } else {
        let chart = flowchart(
            needs
                .iter()
                .take(MAX_DIAGRAM_EDGES)
                .map(|(needed, job)| (needed.as_str(), job.as_str(), None)),
        );
        format!(
            "The diagram shows {} of {} links from a job to a job that waits for it.\n\n{chart}",
            needs.len().min(MAX_DIAGRAM_EDGES),
            needs.len()
        )
    };
    let listing = table(
        ["File", "Workflow", "Job", "Triggers", "Needs"],
        jobs.into_iter(),
    );
    Ok(format!("{diagram}\n## All jobs\n\n{listing}"))
}

#[cfg(test)]
#[path = "export_tests.rs"]
mod tests;
