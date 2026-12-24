//! 0752: the four steps give the same rows with one thread and with several.

use super::*;
use crate::config::model::Config;
use crate::index::orchestrator::ProjectIndexer;
use crate::state::storage::StorageManager;
use camino::Utf8PathBuf;
use std::fs;
use tempfile::TempDir;

/// More than one portion.
const RUST_FILES: usize = PORTION + 16;

#[test]
fn results_come_in_item_order_from_several_threads() {
    let items: Vec<usize> = (0..PORTION * 2 + 3).collect();
    let mut seen = Vec::new();
    with_step_threads(4, || {
        map_in_order(
            &items,
            |item| (*item, rayon::current_thread_index().is_some()),
            |item, (value, pooled)| {
                assert_eq!(*item, value);
                assert!(pooled, "item {item} ran on the calling thread");
                seen.push(value);
                Ok(())
            },
        )
    })
    .expect("map");
    assert_eq!(seen, items);
}

#[test]
fn an_error_of_the_fold_stops_at_that_item() {
    let items: Vec<usize> = (0..PORTION * 2).collect();
    for threads in [1, 4] {
        let mut seen = 0usize;
        let result = with_step_threads(threads, || {
            map_in_order(
                &items,
                |item| *item,
                |_, value| {
                    if value == 70 {
                        return Err(miette::miette!("stop"));
                    }
                    seen += 1;
                    Ok(())
                },
            )
        });
        assert!(result.is_err(), "threads {threads}");
        assert_eq!(seen, 70, "threads {threads}");
    }
}

#[test]
fn a_few_items_stay_on_the_calling_thread() {
    let items: Vec<usize> = (0..MIN_PARALLEL - 1).collect();
    with_step_threads(4, || {
        map_in_order(
            &items,
            |_| rayon::current_thread_index(),
            |_, index| {
                assert_eq!(index, None);
                Ok(())
            },
        )
    })
    .expect("map");
}

fn project() -> TempDir {
    let repo = tempfile::tempdir().expect("repo");
    let root = repo.path();
    for dir in ["src", "web", "py", "go"] {
        fs::create_dir_all(root.join(dir)).expect("dir");
    }
    for n in 0..RUST_FILES {
        let source = format!(
            r#"use axum::Router;
use axum::routing::get;

#[derive(serde::Serialize)]
pub struct Model{n} {{
    pub id: i64,
}}

pub fn helper_{n}() {{
    tracing::info!("helper");
    tracing::error!("failed");
}}

async fn handler_{n}() {{
    helper_{n}();
    shared();
}}

pub fn app_{n}() -> Router {{
    Router::new().route("/items{n}", get(handler_{n}))
}}

pub fn shared() {{}}
"#
        );
        fs::write(root.join(format!("src/m{n:03}.rs")), source).expect("rust");
    }
    fs::write(
        root.join("web/server.ts"),
        r#"import express from "express";
const app = express();
export interface User { id: number; }
function listUsers(req: unknown, res: unknown) { console.log("list"); helper(); }
function helper() {}
app.get("/users", listUsers);
"#,
    )
    .expect("typescript");
    fs::write(
        root.join("py/app.py"),
        r#"import logging
from flask import Flask
from pydantic import BaseModel

app = Flask(__name__)


class Item(BaseModel):
    id: int


@app.route("/items")
def items():
    logging.info("items")
    helper()


def helper():
    pass
"#,
    )
    .expect("python");
    fs::write(
        root.join("go/main.go"),
        r#"package main

import (
	"log/slog"
	"net/http"
)

type User struct {
	ID int `json:"id"`
}

func health(w http.ResponseWriter, r *http.Request) {
	slog.Info("health")
}

func main() {
	http.HandleFunc("/health", health)
}
"#,
    )
    .expect("go");
    repo
}

fn indexed(repo: &TempDir, state: &TempDir, name: &str) -> ProjectIndexer {
    let root = Utf8PathBuf::from_path_buf(repo.path().to_path_buf()).expect("utf8 root");
    let storage = StorageManager::init(&state.path().join(name)).expect("storage");
    let mut indexer = ProjectIndexer::new(storage, root, Config::default());
    indexer.full_index().expect("full index");
    // The steps read the files, also those that a test takes away.
    indexer.clear_content_cache();
    indexer
}

/// Every column but the times of each row, in row order.
fn rows(indexer: &ProjectIndexer, table: &str) -> Vec<Vec<String>> {
    let conn = indexer.storage().get_connection();
    let mut statement = conn
        .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
        .expect("prepare");
    let columns: Vec<usize> = statement
        .column_names()
        .iter()
        .enumerate()
        .filter(|(_, name)| !name.ends_with("_at"))
        .map(|(index, _)| index)
        .collect();
    statement
        .query_map([], |row| {
            columns
                .iter()
                .map(|index| {
                    row.get::<_, rusqlite::types::Value>(*index)
                        .map(|value| format!("{value:?}"))
                })
                .collect::<std::result::Result<Vec<_>, _>>()
        })
        .expect("query")
        .collect::<std::result::Result<Vec<_>, _>>()
        .expect("rows")
}

const TABLES: [&str; 5] = [
    "structural_edges",
    "api_routes",
    "data_models",
    "observability_patterns",
    // Holds the entry points.
    "project_symbols",
];

/// The four steps: their numbers as text.
fn run_steps(indexer: &ProjectIndexer, threads: usize) -> [String; 4] {
    with_step_threads(threads, || {
        let graph = indexer.classify_and_build_call_graph().expect("call graph");
        let routes = indexer.extract_routes().expect("routes");
        let models = indexer.extract_data_models().expect("data models");
        let observability = indexer.extract_observability().expect("observability");
        [
            format!("{graph:?}"),
            format!("{routes:?}"),
            format!("{models:?}"),
            format!("{observability:?}"),
        ]
    })
}

#[test]
fn one_thread_and_several_give_the_same_rows() {
    let repo = project();
    let state = tempfile::tempdir().expect("state");
    let one = indexed(&repo, &state, "one.db");
    let several = indexed(&repo, &state, "several.db");

    assert_eq!(run_steps(&one, 1), run_steps(&several, 4));
    for table in TABLES {
        let expected = rows(&one, table);
        assert!(!expected.is_empty(), "{table} is empty");
        assert_eq!(expected, rows(&several, table), "{table}");
    }
}

#[test]
fn a_file_that_cannot_be_read_counts_alike_on_any_number_of_threads() {
    let repo = project();
    let state = tempfile::tempdir().expect("state");
    let one = indexed(&repo, &state, "one.db");
    let several = indexed(&repo, &state, "several.db");
    // Gone since indexing, and a directory where a file was.
    fs::remove_file(repo.path().join("src/m010.rs")).expect("remove");
    fs::remove_file(repo.path().join("src/m070.rs")).expect("remove");
    fs::create_dir(repo.path().join("src/m070.rs")).expect("directory");

    let expected = run_steps(&one, 1);
    assert_eq!(expected, run_steps(&several, 4));
    assert!(expected[0].contains("files_skipped: 2"), "{}", expected[0]);
    for stats in &expected[1..] {
        assert!(stats.contains("files_skipped: 2"), "{stats}");
    }
    for table in TABLES {
        assert_eq!(rows(&one, table), rows(&several, table), "{table}");
    }
}
