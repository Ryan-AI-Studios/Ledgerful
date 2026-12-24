use crate::index::derived_rows::{self, DerivedTable};
use crate::index::languages;
use crate::index::parallel_steps::{FileOutcome, extract_checked, map_in_order};
use crate::state::storage::StorageManager;
use miette::{IntoDiagnostic, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::{info, warn};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            LogLevel::Trace => "trace",
            LogLevel::Debug => "debug",
            LogLevel::Info => "info",
            LogLevel::Warn => "warn",
            LogLevel::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoggingPattern {
    pub line_start: i32,
    pub level: Option<LogLevel>,
    pub framework: String,
    pub in_test: bool,
    pub confidence: f64,
    pub evidence: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorHandlingPattern {
    pub line_start: i32,
    pub level: Option<LogLevel>,
    pub framework: String,
    pub in_test: bool,
    pub confidence: f64,
    pub evidence: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryPattern {
    pub line_start: i32,
    pub level: Option<LogLevel>,
    pub framework: String,
    pub in_test: bool,
    pub confidence: f64,
    pub evidence: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObservabilityStats {
    pub total_patterns: usize,
    pub error_handling_patterns: usize,
    pub telemetry_patterns: usize,
    pub files_processed: usize,
    /// Files that gave no rows: changed since indexing, unreadable or not parsed.
    #[serde(default)]
    pub files_skipped: usize,
    /// The table stays as it was because it could not be replaced.
    #[serde(default)]
    pub partial: bool,
}

pub struct ObservabilityExtractor<'a> {
    storage: &'a StorageManager,
    repo_path: PathBuf,
    content_cache: Option<&'a HashMap<String, Arc<str>>>,
}

impl<'a> ObservabilityExtractor<'a> {
    pub fn new(storage: &'a StorageManager, repo_path: PathBuf) -> Self {
        Self {
            storage,
            repo_path,
            content_cache: None,
        }
    }

    pub fn with_content_cache(mut self, cache: &'a HashMap<String, Arc<str>>) -> Self {
        self.content_cache = Some(cache);
        self
    }

    pub fn extract(&self) -> Result<ObservabilityStats> {
        let conn = self.storage.get_connection();

        // Before the first input: see `derived_rows::replace_table`.
        let generation = crate::index::call_graph::call_graph_generation(conn)?;

        // 1. Query project_files for all indexed source files
        let mut file_stmt = conn
            .prepare(
                "SELECT id, file_path, language, content_hash FROM project_files \
                 WHERE parse_status != 'DELETED'",
            )
            .into_diagnostic()?;

        let mut file_rows: Vec<(i64, String, Option<String>, Option<String>)> = file_stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .into_diagnostic()?
            .collect::<Result<Vec<_>, _>>()
            .into_diagnostic()?;

        drop(file_stmt);

        // 2. Extract from every source file before the first write
        let mut files_processed = 0usize;
        let mut files_skipped = 0usize;
        // A skipped file that a later run can read: the table cannot be replaced.
        let mut incomplete = false;
        let mut rows: Vec<(i64, Vec<ObservedPattern>)> = Vec::new();

        // Skip non-source language files
        file_rows.retain(|(_, _, language, _)| derived_rows::has_extractors(language.as_deref()));
        let content_cache = self.content_cache;
        let repo_path = self.repo_path.as_path();
        map_in_order(
            &file_rows,
            |(_, file_path, _, content_hash)| {
                extract_checked(
                    content_cache,
                    file_path,
                    content_hash.as_deref(),
                    repo_path,
                    file_patterns,
                )
            },
            |(file_id, file_path, _, _), outcome| {
                match outcome {
                    FileOutcome::Extracted(patterns) => {
                        rows.push((*file_id, patterns));
                        files_processed += 1;
                    }
                    FileOutcome::Changed => {
                        files_skipped += 1;
                        incomplete = true;
                        warn!(
                            path = %file_path,
                            "skipping observability extract: file changed since it was indexed"
                        );
                    }
                    FileOutcome::Unreadable(e) => {
                        files_skipped += 1;
                        warn!(
                            path = %file_path,
                            error = %e,
                            "skipping observability extract: file unreadable"
                        );
                    }
                    FileOutcome::Failed(e) => {
                        files_skipped += 1;
                        incomplete = true;
                        warn!(
                            path = %file_path,
                            error = %e,
                            "skipping observability extract: parse failed"
                        );
                    }
                }
                Ok(())
            },
        )?;

        let replaced = if incomplete {
            derived_rows::set_missing(conn, DerivedTable::Observability)?;
            false
        } else {
            derived_rows::replace_table(
                conn,
                DerivedTable::Observability,
                generation.as_deref(),
                |tx| {
                    let now = chrono::Utc::now().to_rfc3339();
                    for (file_id, patterns) in &rows {
                        insert_patterns(tx, *file_id, patterns, &now)?;
                    }
                    Ok(())
                },
            )?
        };

        let count = |kind: &str| {
            rows.iter()
                .flat_map(|(_, patterns)| patterns)
                .filter(|pattern| pattern.kind == kind)
                .count()
        };
        let total_patterns = if replaced {
            rows.iter().map(|(_, patterns)| patterns.len()).sum()
        } else {
            let existing: i64 = conn
                .query_row("SELECT COUNT(*) FROM observability_patterns", [], |row| {
                    row.get(0)
                })
                .into_diagnostic()?;
            existing as usize
        };
        let error_handling_patterns = count("ERROR_HANDLE");
        let telemetry_patterns = count("TRACE");

        info!(
            "Observability extraction complete: {} patterns ({} error handling, {} telemetry) from {} files",
            total_patterns, error_handling_patterns, telemetry_patterns, files_processed
        );

        Ok(ObservabilityStats {
            total_patterns,
            error_handling_patterns,
            telemetry_patterns,
            files_processed,
            files_skipped,
            partial: !replaced,
        })
    }
}

/// One row of `observability_patterns` for one file.
#[derive(Debug, Clone)]
pub(crate) struct ObservedPattern {
    kind: &'static str,
    line_start: i32,
    level: Option<&'static str>,
    framework: String,
    confidence: f64,
    evidence: String,
    in_test: bool,
}

/// The patterns of one file, at most 1000: logging first, then error handling,
/// then telemetry. Fails when the logging patterns cannot be read.
pub(crate) fn file_patterns(path: &Path, content: &str) -> Result<Vec<ObservedPattern>> {
    // The Rust extractor reads all three lists in one parse: ask it once.
    let (logging, errors, telemetry) = if path.extension().is_some_and(|e| e == "rs") {
        let found = languages::rust::observability::extract_observability(content)?;
        (found.logging, found.errors, found.telemetry)
    } else {
        (
            languages::extract_logging_patterns(path, content)?,
            languages::extract_error_handling(path, content).unwrap_or_default(),
            languages::extract_telemetry_patterns(path, content).unwrap_or_default(),
        )
    };
    let mut found: Vec<ObservedPattern> = logging
        .into_iter()
        .map(|p| ObservedPattern {
            kind: "LOG",
            line_start: p.line_start,
            level: p.level.as_ref().map(LogLevel::as_str),
            framework: p.framework,
            confidence: p.confidence,
            evidence: p.evidence,
            in_test: p.in_test,
        })
        .collect();
    found.extend(errors.into_iter().map(|p| ObservedPattern {
        kind: "ERROR_HANDLE",
        line_start: p.line_start,
        level: p.level.as_ref().map(LogLevel::as_str),
        framework: p.framework,
        confidence: p.confidence,
        evidence: p.evidence,
        in_test: p.in_test,
    }));
    found.extend(telemetry.into_iter().map(|p| ObservedPattern {
        kind: "TRACE",
        line_start: p.line_start,
        level: p.level.as_ref().map(LogLevel::as_str),
        framework: p.framework,
        confidence: p.confidence,
        evidence: p.evidence,
        in_test: p.in_test,
    }));
    found.truncate(1000);
    Ok(found)
}

pub(crate) fn insert_patterns(
    conn: &rusqlite::Connection,
    file_id: i64,
    patterns: &[ObservedPattern],
    now: &str,
) -> Result<()> {
    let mut stmt = conn
        .prepare_cached(
            "INSERT INTO observability_patterns \
             (file_id, line_start, pattern_kind, level, framework, confidence, evidence, in_test, last_indexed_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )
        .into_diagnostic()?;
    for pattern in patterns {
        stmt.execute(rusqlite::params![
            file_id,
            pattern.line_start,
            pattern.kind,
            pattern.level,
            pattern.framework,
            pattern.confidence,
            pattern.evidence,
            pattern.in_test as i32,
            now,
        ])
        .into_diagnostic()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::migrations::get_migrations;
    use rusqlite::Connection;

    fn in_memory_storage() -> StorageManager {
        let conn = Connection::open_in_memory().unwrap();
        let mut conn = conn;
        get_migrations().to_latest(&mut conn).unwrap();
        StorageManager::init_from_conn(conn)
    }

    #[test]
    fn test_log_level_as_str() {
        assert_eq!(LogLevel::Trace.as_str(), "trace");
        assert_eq!(LogLevel::Debug.as_str(), "debug");
        assert_eq!(LogLevel::Info.as_str(), "info");
        assert_eq!(LogLevel::Warn.as_str(), "warn");
        assert_eq!(LogLevel::Error.as_str(), "error");
    }

    #[test]
    fn test_observability_stats_serialization() {
        let stats = ObservabilityStats {
            total_patterns: 42,
            error_handling_patterns: 15,
            telemetry_patterns: 8,
            files_processed: 10,
            files_skipped: 0,
            partial: false,
        };
        let json = serde_json::to_string(&stats).unwrap();
        assert!(json.contains("total_patterns"));
        assert!(json.contains("error_handling_patterns"));
        assert!(json.contains("telemetry_patterns"));
        assert!(json.contains("files_processed"));
    }

    #[test]
    fn test_logging_pattern_fields() {
        let pattern = LoggingPattern {
            line_start: 10,
            level: Some(LogLevel::Info),
            framework: "tracing".to_string(),
            in_test: false,
            confidence: 1.0,
            evidence: "tracing::info!(\"message\")".to_string(),
        };
        assert_eq!(pattern.line_start, 10);
        assert_eq!(pattern.level.as_ref().unwrap().as_str(), "info");
        assert_eq!(pattern.framework, "tracing");
        assert!(!pattern.in_test);
    }

    #[test]
    fn test_clear_and_insert_observability_patterns() {
        let storage = in_memory_storage();
        let conn = storage.get_connection();

        // Insert a project_files row
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            ("src/lib.rs", "Rust", "hash_obs", 1024, "2026-05-01T00:00:00Z"),
        ).unwrap();
        let file_id = conn.last_insert_rowid();

        // Insert a pattern
        conn.execute(
            "INSERT INTO observability_patterns (file_id, line_start, pattern_kind, level, framework, confidence, evidence, in_test, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![file_id, 42i64, "LOG", "info", "tracing", 1.0_f64, Some("tracing::info! call"), 0i64, "2026-05-01T00:00:00Z"],
        ).unwrap();

        // Verify pattern exists
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM observability_patterns", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 1);

        // Delete pattern for this file
        conn.execute(
            "DELETE FROM observability_patterns WHERE file_id = ?1 AND pattern_kind = 'LOG'",
            [file_id],
        )
        .unwrap();

        // Verify pattern was deleted
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM observability_patterns", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn test_error_handling_pattern_fields() {
        let pattern = ErrorHandlingPattern {
            line_start: 15,
            level: Some(LogLevel::Error),
            framework: "unwrap".to_string(),
            in_test: false,
            confidence: 1.0,
            evidence: "syntactic: unwrap call".to_string(),
        };
        assert_eq!(pattern.line_start, 15);
        assert_eq!(pattern.level.as_ref().unwrap().as_str(), "error");
        assert_eq!(pattern.framework, "unwrap");
        assert!(!pattern.in_test);
    }

    #[test]
    fn test_clear_and_insert_error_handle_patterns() {
        let storage = in_memory_storage();
        let conn = storage.get_connection();

        // Insert a project_files row
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            ("src/lib.rs", "Rust", "hash_eh", 1024, "2026-05-01T00:00:00Z"),
        ).unwrap();
        let file_id = conn.last_insert_rowid();

        // Insert an ERROR_HANDLE pattern
        conn.execute(
            "INSERT INTO observability_patterns (file_id, line_start, pattern_kind, level, framework, confidence, evidence, in_test, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![file_id, 10i64, "ERROR_HANDLE", "error", "unwrap", 1.0_f64, Some("syntactic: unwrap call"), 0i64, "2026-05-01T00:00:00Z"],
        ).unwrap();

        // Verify pattern exists
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM observability_patterns", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 1);

        // Delete ERROR_HANDLE patterns for this file
        conn.execute(
            "DELETE FROM observability_patterns WHERE file_id = ?1 AND pattern_kind = 'ERROR_HANDLE'",
            [file_id],
        )
        .unwrap();

        // Verify pattern was deleted
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM observability_patterns", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 0);
    }
}
