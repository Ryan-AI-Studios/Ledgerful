use crate::config::load::load_config;
use crate::contracts::index::{ContractsIndexSummary, index_contracts};
use crate::docs::index::run_docs_index;
use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use miette::{IntoDiagnostic, Result};
use rusqlite::Connection;
use serde::Serialize;
use std::path::Path;
use tracing::warn;

/// What `index --docs` did to the document chunks.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DocsIndexReport {
    schema_version: u32,
    kind: &'static str,
    files_crawled: usize,
    chunks_new: usize,
    chunks_updated: usize,
    chunks_deleted: usize,
    /// Why no document was read.
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped: Option<&'static str>,
}

impl DocsIndexReport {
    fn new(skipped: Option<&'static str>) -> Self {
        Self {
            schema_version: 1,
            kind: "indexDocs",
            files_crawled: 0,
            chunks_new: 0,
            chunks_updated: 0,
            chunks_deleted: 0,
            skipped,
        }
    }

    /// One JSON document on stdout under `json`, else one line. When a later
    /// part follows, stdout is its own under `json` and the line goes to stderr.
    pub(crate) fn emit(&self, json: bool, followed: bool) -> Result<()> {
        if json && !followed {
            println!("{}", serde_json::to_string(self).into_diagnostic()?);
            return Ok(());
        }
        let line = match self.skipped {
            Some(reason) => reason.to_string(),
            None => format!(
                "Docs indexed: {} files, {} new chunks, {} updated, {} deleted.",
                self.files_crawled, self.chunks_new, self.chunks_updated, self.chunks_deleted
            ),
        };
        if json {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
        Ok(())
    }
}

pub(crate) fn execute_docs_index(
    layout: &Layout,
    storage: &StorageManager,
) -> Result<DocsIndexReport> {
    let config = match load_config(layout) {
        Ok(c) => c,
        Err(e) => {
            warn!("Failed to load config: {:#}", e);
            return Ok(DocsIndexReport::new(Some(
                "No doc paths configured — skipping doc index.",
            )));
        }
    };

    if config.docs.include.is_empty() {
        return Ok(DocsIndexReport::new(Some(
            "No doc paths configured in [docs].include — skipping doc index.",
        )));
    }

    let conn = storage.get_connection();
    let summary = run_docs_index(&config, &layout.root, conn)
        .map_err(|e| miette::miette!("Docs index failed: {}", e))?;

    Ok(DocsIndexReport {
        files_crawled: summary.files_crawled,
        chunks_new: summary.chunks_new,
        chunks_updated: summary.chunks_updated,
        chunks_deleted: summary.chunks_deleted,
        ..DocsIndexReport::new(None)
    })
}

/// A notice beside the result: stderr under `--json`.
fn notice(json: bool, message: &str) {
    if json {
        eprintln!("{message}");
    } else {
        println!("{message}");
    }
}

pub(crate) fn execute_contracts_index(
    layout: &Layout,
    db_path: &Path,
    json: bool,
) -> Result<ContractsIndexSummary> {
    let config = match load_config(layout) {
        Ok(c) => c,
        Err(e) => {
            warn!("Failed to load config: {:#}", e);
            notice(json, "No contracts config — skipping contract index.");
            return Ok(Default::default());
        }
    };

    if config.contracts.spec_paths.is_empty() {
        notice(
            json,
            "No spec paths configured in [contracts].spec_paths — skipping contract index.",
        );
        return Ok(Default::default());
    }

    let conn = Connection::open(db_path).into_diagnostic()?;
    let summary = index_contracts(&config.contracts, &conn, &config.local_model, &layout.root)
        .map_err(|e| miette::miette!("Contract index failed: {}", e))?;

    Ok(summary)
}
