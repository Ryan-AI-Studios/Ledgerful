//! 0807: a function that only an attribute names, such as
//! `#[serde(default = "f")]` or `#[arg(value_parser = f)]`, is used by it.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

const MAIN: &str = "\
mod cli;
mod config;
mod limits;

fn main() {
    config::load();
}
";

const CONFIG: &str = "\
use crate::limits;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(default = \"Self::empty\")]
pub(crate) struct Settings {
    #[serde(default = \"default_port\")]
    port: u16,
    #[serde(default = \"limits::default_size\", skip_serializing_if = \"is_small\")]
    size: usize,
    #[serde(deserialize_with = \"read_name\", serialize_with = \"crate::limits::write_name\")]
    name: String,
    #[cfg_attr(feature = \"x\", serde(with = \"codec\"))]
    data: u8,
    /// unused
    #[serde(default = \"Vec::new\", rename = \"renamed_only\")]
    list: Vec<u8>,
}

impl Settings {
    fn empty() -> Self {
        todo!()
    }
}

fn default_port() -> u16 { 80 }
fn is_small(size: &usize) -> bool { *size < 2 }
fn read_name() {}
fn renamed_only() {}
fn unused() {}
fn from_inner() -> u8 { 1 }
fn in_body() -> u8 { 2 }

mod codec {
    pub fn serialize() {}
    pub fn deserialize() {}
}

mod inner {
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Inner {
        #[serde(default = \"super::from_inner\")]
        a: u8,
        #[serde(default = \"deep\")]
        b: u8,
    }

    fn deep() -> u8 { 3 }
}

pub(crate) fn load() {
    #[derive(Deserialize)]
    struct Local {
        #[serde(default = \"in_body\")]
        a: u8,
    }
}
";

const CLI: &str = "\
use crate::limits;

#[derive(clap::Parser)]
struct Args {
    #[arg(long, value_parser = parse_level)]
    level: u8,
    #[arg(long, default_value_t = limits::jobs())]
    jobs: usize,
    #[arg(long, help = \"unused\", value_parser = clap::value_parser!(u16))]
    port: u16,
}

fn parse_level(text: &str) -> Result<u8, String> { Ok(0) }
";

const LIMITS: &str = "\
pub(crate) fn default_size() -> usize { 4 }
pub(crate) fn write_name() {}
pub(crate) fn jobs() -> usize { 8 }
";

const USES: [&str; 12] = [
    "src/cli.rs -> src/cli.rs:parse_level names",
    "src/cli.rs -> src/limits.rs:jobs names",
    "src/config.rs -> src/config.rs:Settings.empty names",
    "src/config.rs -> src/config.rs:deep names",
    "src/config.rs -> src/config.rs:default_port names",
    "src/config.rs -> src/config.rs:deserialize names",
    "src/config.rs -> src/config.rs:from_inner names",
    "src/config.rs -> src/config.rs:is_small names",
    "src/config.rs -> src/config.rs:read_name names",
    "src/config.rs -> src/config.rs:serialize names",
    "src/config.rs -> src/limits.rs:default_size names",
    "src/config.rs -> src/limits.rs:write_name names",
];

fn ledgerful(root: &Path, args: &[&str]) -> String {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    stdout
}

fn strings(root: &Path, sql: &str) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut statement = conn.prepare(sql).unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// `file -> file:function calls|names` of every use outside a function.
fn uses(root: &Path) -> Vec<String> {
    strings(
        root,
        "SELECT uf.file_path || ' -> ' || cf.file_path || ':' || c.qualified_name \
                || CASE u.is_call WHEN 1 THEN ' calls' ELSE ' names' END \
         FROM file_uses u \
         JOIN project_files uf ON uf.id = u.file_id \
         JOIN project_symbols c ON c.id = u.callee_symbol_id \
         JOIN project_files cf ON cf.id = c.file_id \
         ORDER BY 1",
    )
}

/// The uses with their line, and the links of the functions.
fn rows(root: &Path) -> Vec<String> {
    let mut rows = strings(
        root,
        "SELECT uf.file_path || ':' || u.line || ' ' || c.qualified_name || ' ' || u.evidence \
         FROM file_uses u \
         JOIN project_files uf ON uf.id = u.file_id \
         JOIN project_symbols c ON c.id = u.callee_symbol_id \
         ORDER BY 1",
    );
    rows.extend(strings(
        root,
        "SELECT s.qualified_name || ' -> ' || c.qualified_name || ' ' || e.evidence \
         FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         JOIN project_symbols c ON c.id = e.callee_symbol_id \
         ORDER BY 1",
    ));
    rows
}

fn unreachable_names(root: &Path) -> Vec<String> {
    let stdout = ledgerful(
        root,
        &["dead-code", "--json", "--threshold", "0", "--limit", "50"],
    );
    let report: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let mut names: Vec<String> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| {
            finding["factors"].as_array().is_some_and(|factors| {
                factors
                    .iter()
                    .any(|factor| factor == "unreachableFromEntrypoints")
            })
        })
        .filter_map(|finding| finding["symbolName"].as_str().map(str::to_string))
        .collect();
    names.sort();
    names
}

#[test]
#[allow(non_snake_case)]
fn a_function_that_an_attribute_names_is_used__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    let write = |path: &str, content: &str| {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    };
    write(".git/info/exclude", "home/\n.ledgerful/\n");
    write("Cargo.toml", MANIFEST);
    write("src/main.rs", MAIN);
    write("src/config.rs", CONFIG);
    write("src/cli.rs", CLI);
    write("src/limits.rs", LIMITS);
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index", "--analyze-graph"]);

    assert_eq!(uses(root), USES);
    let found = rows(root);
    // The line is that of the attribute.
    for row in [
        "src/config.rs:7 default_port value:default_port",
        "load -> in_body value:in_body",
    ] {
        assert!(found.iter().any(|r| r == row), "{row}: {found:?}");
    }
    assert_eq!(unreachable_names(root), ["renamed_only", "unused"]);

    write(
        "src/config.rs",
        &format!(
            "{}fn other_port() -> u16 {{ 81 }}\n",
            CONFIG.replace("\"default_port\"", "\"other_port\"")
        ),
    );
    ledgerful(root, &["index", "--incremental"]);
    let after = rows(root);
    assert!(
        after
            .iter()
            .any(|r| r == "src/config.rs:7 other_port value:other_port"),
        "{after:?}"
    );
    ledgerful(root, &["index", "--analyze-graph"]);
    assert_eq!(after, rows(root));
    assert_eq!(
        unreachable_names(root),
        ["default_port", "renamed_only", "unused"]
    );
}
