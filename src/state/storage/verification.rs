use crate::state::storage::connection::StorageManager;
use crate::verify::no_checks::marker_from_plan_json;
use miette::{IntoDiagnostic, Result};
use std::collections::HashMap;

#[path = "verification_capture.rs"]
mod verification_capture;
#[path = "verification_capture_write.rs"]
mod verification_capture_write;
#[cfg(target_os = "linux")]
pub(crate) use verification_capture::TransactionStage;
pub(crate) use verification_capture::{CaptureUnavailable, VerificationCaptureCommit};
pub(crate) use verification_capture_write::{
    AttemptIdentity, PlanningAttemptKind, PlanningCaptureCommit, PreparedExecutedAttempt,
};

/// The latest verification run, its no-checks marker and the latest run that
/// checked something (H-A health).
#[derive(Debug, Clone)]
pub struct LatestRunsForHealth {
    pub latest: (i64, String, bool),
    pub latest_marker: Option<String>,
    pub checked: Option<(i64, String, bool)>,
}

/// One row of the per-date verification trend (`/api/verify/history`).
#[derive(Debug, Clone)]
pub struct VerificationTrendRow {
    pub date: String,
    pub passed: u64,
    pub failed: u64,
}

/// Per-step verification aggregates (`/api/verify/steps`).
#[derive(Debug, Clone)]
pub struct VerificationStepStatsRow {
    pub command: String,
    pub total: u64,
    pub passed: u64,
    pub average_duration_ms: f64,
    pub last_run_at: String,
    pub recent_failures: u64,
}

/// One raw joined row of the SOC2 verification-history export
/// (`verification_runs` × `verification_results`). Owned by `state/` so all
/// SQL stays inside `StorageManager`; the export module only consumes the
/// rows. Ordering matches the SQL `ORDER BY run_timestamp DESC, command ASC`
/// so the CSV emitted by the export is deterministic.
#[derive(Debug, Clone)]
pub struct VerificationExportRow {
    pub run_timestamp: String,
    pub overall_pass: bool,
    pub command: String,
    pub exit_code: i32,
    pub duration_ms: i64,
}

impl StorageManager {
    pub fn save_verification_run(
        &self,
        timestamp: &str,
        plan_json: Option<&str>,
        overall_pass: bool,
        tx_id: Option<&str>,
    ) -> Result<i64> {
        debug_assert!(
            !self.is_read_only,
            "write called on read-only StorageManager"
        );
        self.conn
            .execute(
                "INSERT INTO verification_runs (timestamp, plan_json, overall_pass, tx_id) VALUES (?1, ?2, ?3, ?4)",
                (timestamp, plan_json, overall_pass as i32, tx_id),
            )
            .into_diagnostic()?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn save_verification_result(
        &self,
        run_id: i64,
        command: &str,
        exit_code: i32,
        duration_ms: u64,
        truncated: bool,
        tx_id: Option<&str>,
    ) -> Result<()> {
        debug_assert!(
            !self.is_read_only,
            "write called on read-only StorageManager"
        );
        self.conn
            .execute(
                "INSERT INTO verification_results (run_id, command, exit_code, duration_ms, truncated, tx_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                (run_id, command, exit_code, duration_ms as i64, truncated as i32, tx_id),
            )
            .into_diagnostic()?;
        Ok(())
    }

    pub fn get_latest_verification_run(&self) -> Result<Option<(i64, String, bool)>> {
        let result = self.conn.query_row(
            "SELECT id, timestamp, overall_pass FROM verification_runs ORDER BY id DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, i64>(2)? != 0)),
        );

        match result {
            Ok(row) => Ok(Some(row)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e).into_diagnostic(),
        }
    }

    pub fn get_latest_verification_runs_for_health(&self) -> Result<Option<LatestRunsForHealth>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, timestamp, overall_pass, CASE WHEN instr(COALESCE(plan_json, ''), 'noChecks') > 0 THEN plan_json END FROM verification_runs ORDER BY id DESC LIMIT 500",
            )
            .into_diagnostic()?;
        let mut rows = stmt.query([]).into_diagnostic()?;
        let mut latest: Option<(i64, String, bool)> = None;
        let mut latest_marker: Option<String> = None;
        let mut checked: Option<(i64, String, bool)> = None;
        while let Some(row) = rows.next().into_diagnostic()? {
            let id = row.get::<_, i64>(0).into_diagnostic()?;
            let timestamp = row.get::<_, String>(1).into_diagnostic()?;
            let overall_pass = row.get::<_, i64>(2).into_diagnostic()? != 0;
            let plan_json = row.get::<_, Option<String>>(3).into_diagnostic()?;
            let marker = if overall_pass {
                plan_json.as_deref().and_then(marker_from_plan_json)
            } else {
                None
            };
            let run = (id, timestamp, overall_pass);
            if latest.is_none() {
                if marker.is_none() {
                    return Ok(Some(LatestRunsForHealth {
                        latest: run.clone(),
                        latest_marker: None,
                        checked: Some(run),
                    }));
                }
                latest_marker = marker;
                latest = Some(run);
            } else if marker.is_none() {
                checked = Some(run);
                break;
            }
        }
        match latest {
            Some(latest) => Ok(Some(LatestRunsForHealth {
                latest,
                latest_marker,
                checked,
            })),
            None => Ok(None),
        }
    }

    pub fn get_verification_run_no_checks(&self, run_id: i64) -> Result<Option<String>> {
        let result = self.conn.query_row(
            "SELECT plan_json FROM verification_runs WHERE id = ?1",
            [run_id],
            |row| row.get::<_, Option<String>>(0),
        );

        match result {
            Ok(Some(text)) => Ok(marker_from_plan_json(&text)),
            Ok(None) | Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e).into_diagnostic(),
        }
    }

    /// Latest verification run with a non-null, non-empty `tx_id` (bound run).
    ///
    /// Bound runs are produced by `verify --tx-id` or commit-path hooks. Unbound
    /// runs (global repo verifies) are excluded so policy cannot be satisfied by
    /// an unrelated later verify. Deterministic: `ORDER BY id DESC LIMIT 1`.
    ///
    /// Returns `(id, timestamp, overall_pass, tx_id)`.
    pub fn get_latest_bound_verification_run(&self) -> Result<Option<(i64, String, bool, String)>> {
        let result = self.conn.query_row(
            "SELECT id, timestamp, overall_pass, tx_id \
             FROM verification_runs \
             WHERE tx_id IS NOT NULL AND TRIM(tx_id) != '' \
             ORDER BY id DESC LIMIT 1",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get::<_, i64>(2)? != 0,
                    row.get(3)?,
                ))
            },
        );

        match result {
            Ok(row) => Ok(Some(row)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e).into_diagnostic(),
        }
    }

    /// Bound verification runs newest-first (`ORDER BY id DESC`), capped at `limit`.
    ///
    /// Used by policy `verification_must_pass` in `--pr` mode to find a run whose
    /// `tx_id` maps to a ledger entity covering the evaluation change set.
    /// Returns `(id, timestamp, overall_pass, tx_id)` rows.
    pub fn list_bound_verification_runs(
        &self,
        limit: usize,
    ) -> Result<Vec<(i64, String, bool, String)>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, timestamp, overall_pass, tx_id \
                 FROM verification_runs \
                 WHERE tx_id IS NOT NULL AND TRIM(tx_id) != '' \
                 ORDER BY id DESC \
                 LIMIT ?1",
            )
            .into_diagnostic()?;

        let rows = stmt
            .query_map(rusqlite::params![limit as i64], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get::<_, i64>(2)? != 0,
                    row.get(3)?,
                ))
            })
            .into_diagnostic()?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.into_diagnostic()?);
        }
        Ok(out)
    }

    /// Aggregate `verification_runs` into per-date pass/fail counts over the
    /// last `days` days. Dates with no runs are omitted (deterministic: only
    /// dates that have at least one run appear, sorted ascending by date).
    ///
    /// `cutoff_iso` is an RFC 3339 / ISO 8601 timestamp; rows whose `timestamp`
    /// is lexically `>= cutoff_iso` are included. SQLite's `DATE()` parser
    /// accepts the RFC 3339 form stored by `save_verification_run`.
    pub fn get_verification_history(&self, cutoff_iso: &str) -> Result<Vec<VerificationTrendRow>> {
        // 0699: a passing run whose plan_json has the top-level noChecks marker
        // counts as neither passed nor failed, and a date with only marked runs
        // is omitted. The substring test has no index, so this scans the rows
        // in the requested date range (no index serves the substring test and
        // no migration is allowed).
        let mut stmt = self
            .conn
            .prepare(
                "SELECT DATE(timestamp), overall_pass, \
                        CASE WHEN instr(COALESCE(plan_json, ''), 'noChecks') > 0 THEN plan_json END \
                 FROM verification_runs \
                 WHERE timestamp >= ?1 \
                 ORDER BY DATE(timestamp) ASC, id ASC",
            )
            .into_diagnostic()?;

        let rows = stmt
            .query_map(rusqlite::params![cutoff_iso], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? != 0,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
            .into_diagnostic()?;

        let mut counts: std::collections::BTreeMap<String, (u64, u64)> =
            std::collections::BTreeMap::new();
        for row in rows {
            let (date, overall_pass, candidate_plan) = row.into_diagnostic()?;
            if overall_pass
                && candidate_plan
                    .as_deref()
                    .is_some_and(|text| marker_from_plan_json(text).is_some())
            {
                continue;
            }
            let entry = counts.entry(date).or_insert((0, 0));
            if overall_pass {
                entry.0 += 1;
            } else {
                entry.1 += 1;
            }
        }

        let mut out = Vec::new();
        for (date, (passed, failed)) in counts {
            if passed == 0 && failed == 0 {
                continue;
            }
            out.push(VerificationTrendRow {
                date,
                passed,
                failed,
            });
        }
        Ok(out)
    }

    /// Per-step verification aggregates across all history, plus recent-failure
    /// counts within the last `recent_run_count` verification runs.
    pub fn get_verification_step_stats(
        &self,
        recent_run_count: usize,
    ) -> Result<Vec<VerificationStepStatsRow>> {
        let mut agg_stmt = self
            .conn
            .prepare(
                "SELECT vr.command, \
                        COUNT(*) AS total, \
                        SUM(CASE WHEN vr.exit_code = 0 THEN 1 ELSE 0 END) AS passed, \
                        AVG(vr.duration_ms) AS avg_ms, \
                        MAX(r.timestamp) AS last_run_at \
                 FROM verification_results vr \
                 JOIN verification_runs r ON vr.run_id = r.id \
                 GROUP BY vr.command",
            )
            .into_diagnostic()?;

        let agg_rows = agg_stmt
            .query_map([], |row| {
                let avg_ms: Option<f64> = row.get(3)?;
                Ok(VerificationStepStatsRow {
                    command: row.get(0)?,
                    total: row.get::<_, i64>(1)? as u64,
                    passed: row.get::<_, i64>(2)? as u64,
                    average_duration_ms: avg_ms.unwrap_or(0.0),
                    last_run_at: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    recent_failures: 0,
                })
            })
            .into_diagnostic()?;

        let mut by_command: std::collections::HashMap<String, VerificationStepStatsRow> =
            std::collections::HashMap::new();
        for row in agg_rows {
            let row = row.into_diagnostic()?;
            by_command.insert(row.command.clone(), row);
        }

        // Recent-failure counts within the last `recent_run_count` runs.
        let mut recent_stmt = self
            .conn
            .prepare(
                "SELECT vr.command, \
                        SUM(CASE WHEN vr.exit_code != 0 THEN 1 ELSE 0 END) AS recent_failures \
                 FROM verification_results vr \
                 WHERE vr.run_id IN ( \
                     SELECT id FROM verification_runs ORDER BY id DESC LIMIT ?1 \
                 ) \
                 GROUP BY vr.command",
            )
            .into_diagnostic()?;

        let recent_rows = recent_stmt
            .query_map(rusqlite::params![recent_run_count as i64], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64))
            })
            .into_diagnostic()?;

        for row in recent_rows {
            let (command, recent_failures) = row.into_diagnostic()?;
            if let Some(stats) = by_command.get_mut(&command) {
                stats.recent_failures = recent_failures;
            }
        }

        let mut out: Vec<VerificationStepStatsRow> = by_command.into_values().collect();
        out.sort_by(|a, b| a.command.cmp(&b.command));
        Ok(out)
    }

    /// Raw joined `verification_runs` × `verification_results` rows for the
    /// SOC2 evidence export's `verification_history.csv`. Persistence is owned
    /// by `state/`: the join and ordering live here, the export module only
    /// formats the rows into CSV.
    pub fn get_verification_export_rows(&self) -> Result<Vec<VerificationExportRow>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT r.timestamp, r.overall_pass, vr.command, vr.exit_code, vr.duration_ms \
                 FROM verification_results vr \
                 JOIN verification_runs r ON vr.run_id = r.id \
                 ORDER BY r.timestamp DESC, vr.command ASC",
            )
            .into_diagnostic()?;

        let rows = stmt.query_map([], |row| {
            Ok(VerificationExportRow {
                run_timestamp: row.get(0)?,
                overall_pass: row.get::<_, i64>(1)? != 0,
                command: row.get(2)?,
                exit_code: row.get(3)?,
                duration_ms: row.get(4)?,
            })
        });

        let mut out = Vec::new();
        for row in rows.into_diagnostic()? {
            out.push(row.into_diagnostic()?);
        }
        Ok(out)
    }

    /// Build a `command -> description` map for the friendly step `name` field
    /// of `/api/verify/steps`, by parsing `plan_json` from the most recent
    /// `plan_run_limit` verification runs.
    pub fn get_verification_command_descriptions(
        &self,
        plan_run_limit: usize,
    ) -> Result<HashMap<String, String>> {
        use crate::verify::plan::VerificationPlan;

        let mut stmt = self
            .conn
            .prepare(
                "SELECT plan_json FROM verification_runs \
                 WHERE plan_json IS NOT NULL AND plan_json != '' \
                 ORDER BY id DESC LIMIT ?1",
            )
            .into_diagnostic()?;

        let rows = stmt
            .query_map(rusqlite::params![plan_run_limit as i64], |row| {
                row.get::<_, Option<String>>(0)
            })
            .into_diagnostic()?;

        let mut map: HashMap<String, String> = HashMap::new();
        for row in rows {
            let row = row.into_diagnostic()?;
            let Some(json) = row else { continue };
            let Ok(plan) = serde_json::from_str::<VerificationPlan>(&json) else {
                continue;
            };
            for step in plan.steps {
                // First (latest) description wins per command.
                map.entry(step.command).or_insert(step.description);
            }
        }
        Ok(map)
    }

    /// Per-snapshot total hotspot counts for the `limit` most recent distinct
    /// `hotspot_history` timestamps, ordered newest-first.
    pub fn get_latest_hotspot_snapshot_totals(&self, limit: usize) -> Result<Vec<u64>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT COUNT(*) AS total \
                 FROM hotspot_history \
                 GROUP BY timestamp \
                 ORDER BY timestamp DESC \
                 LIMIT ?1",
            )
            .into_diagnostic()?;

        let rows = stmt
            .query_map(rusqlite::params![limit as i64], |row| {
                Ok(row.get::<_, i64>(0)? as u64)
            })
            .into_diagnostic()?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.into_diagnostic()?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use crate::state::storage::connection::in_memory_storage;

    #[test]
    fn test_save_verification_run() {
        let storage = in_memory_storage();
        let id = storage
            .save_verification_run("2026-01-01T00:00:00Z", Some(r#"{"steps":[]}"#), true, None)
            .unwrap();
        assert!(id > 0);

        let latest = storage.get_latest_verification_run().unwrap().unwrap();
        assert_eq!(latest.0, id);
        assert!(latest.2);
    }

    #[test]
    fn test_save_verification_result() {
        let storage = in_memory_storage();
        let run_id = storage
            .save_verification_run("2026-01-01T00:00:00Z", None, false, None)
            .unwrap();
        storage
            .save_verification_result(run_id, "cargo test", 1, 3000, false, None)
            .unwrap();
    }

    #[test]
    fn test_get_latest_verification_run_empty() {
        let storage = in_memory_storage();
        let result = storage.get_latest_verification_run().unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_get_latest_bound_verification_run_ignores_unbound() {
        let storage = in_memory_storage();
        // Unbound only → no bound run.
        storage
            .save_verification_run("2026-01-01T00:00:00Z", None, true, None)
            .unwrap();
        assert!(
            storage
                .get_latest_bound_verification_run()
                .unwrap()
                .is_none()
        );

        // Empty-string tx_id is also unbound.
        storage
            .save_verification_run("2026-01-01T00:00:01Z", None, true, Some(""))
            .unwrap();
        assert!(
            storage
                .get_latest_bound_verification_run()
                .unwrap()
                .is_none()
        );

        // Bound pass is selected even if a later unbound exists.
        let bound_id = storage
            .save_verification_run("2026-01-01T00:00:02Z", None, false, Some("tx-bound-1"))
            .unwrap();
        storage
            .save_verification_run("2026-01-01T00:00:03Z", None, true, None)
            .unwrap();
        let latest = storage
            .get_latest_bound_verification_run()
            .unwrap()
            .unwrap();
        assert_eq!(latest.0, bound_id);
        assert!(!latest.2);
        assert_eq!(latest.3, "tx-bound-1");

        // Newer bound wins.
        let newer = storage
            .save_verification_run("2026-01-01T00:00:04Z", None, true, Some("tx-bound-2"))
            .unwrap();
        let latest = storage
            .get_latest_bound_verification_run()
            .unwrap()
            .unwrap();
        assert_eq!(latest.0, newer);
        assert!(latest.2);
        assert_eq!(latest.3, "tx-bound-2");

        let listed = storage.list_bound_verification_runs(10).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].3, "tx-bound-2");
        assert_eq!(listed[1].3, "tx-bound-1");
    }

    #[test]
    fn test_get_latest_hotspot_snapshot_totals_orders_newest_first() {
        // Seed two snapshots with distinct row counts so the method returns
        // per-snapshot totals ordered newest-first. Also pins the empty-DB
        // and single-snapshot (zero-guard adjacent) paths.
        let storage = in_memory_storage();

        // No rows yet → empty result, not an error.
        assert!(
            storage
                .get_latest_hotspot_snapshot_totals(2)
                .unwrap()
                .is_empty()
        );

        // Older snapshot: 4 rows at 2026-06-19T09:00:00Z.
        for i in 0..4 {
            storage
                .get_connection()
                .execute(
                    "INSERT INTO hotspot_history \
                     (file_path, score, display_score, complexity, frequency, timestamp) \
                     VALUES (?1, 1.0, 1.0, 1, 1.0, '2026-06-19T09:00:00Z')",
                    rusqlite::params![format!("src/old{i}.rs")],
                )
                .unwrap();
        }
        // Newer snapshot: 5 rows at 2026-06-20T09:00:00Z.
        for i in 0..5 {
            storage
                .get_connection()
                .execute(
                    "INSERT INTO hotspot_history \
                     (file_path, score, display_score, complexity, frequency, timestamp) \
                     VALUES (?1, 2.0, 2.0, 2, 2.0, '2026-06-20T09:00:00Z')",
                    rusqlite::params![format!("src/new{i}.rs")],
                )
                .unwrap();
        }

        // limit=2 → [newer=5, older=4] (newest first).
        let totals = storage.get_latest_hotspot_snapshot_totals(2).unwrap();
        assert_eq!(totals, vec![5, 4]);

        // limit=1 → only the newest snapshot's total.
        let totals_one = storage.get_latest_hotspot_snapshot_totals(1).unwrap();
        assert_eq!(totals_one, vec![5]);

        // limit larger than the number of distinct snapshots → returns all
        // available, still newest-first.
        let totals_over = storage.get_latest_hotspot_snapshot_totals(10).unwrap();
        assert_eq!(totals_over, vec![5, 4]);
    }

    #[test]
    fn test_get_latest_hotspot_snapshot_totals_single_snapshot() {
        // One distinct timestamp → one total. This is the adjacent coverage
        // for the `older_total == 0` division-by-zero guard in
        // `fetch_hotspot_delta_percent`: a DISTINCT timestamp always has
        // COUNT>=1, so `older_total` can only be 0 if the caller passes a
        // synthetic zero. The guard is retained as defensive code.
        let storage = in_memory_storage();
        storage
            .get_connection()
            .execute(
                "INSERT INTO hotspot_history \
                 (file_path, score, display_score, complexity, frequency, timestamp) \
                 VALUES ('src/only.rs', 1.0, 1.0, 1, 1.0, '2026-06-20T09:00:00Z')",
                [],
            )
            .unwrap();
        let totals = storage.get_latest_hotspot_snapshot_totals(2).unwrap();
        assert_eq!(totals, vec![1]);
    }

    #[test]
    fn pin_verification_history_counts_unmarked_passes_and_failures() {
        let storage = in_memory_storage();
        storage
            .save_verification_run("2026-01-01T00:00:00Z", Some(r#"{"steps":[]}"#), true, None)
            .unwrap();
        storage
            .save_verification_run("2026-01-01T00:00:01Z", Some(r#"{"steps":[]}"#), true, None)
            .unwrap();
        storage
            .save_verification_run("2026-01-01T00:00:02Z", Some(r#"{"steps":[]}"#), false, None)
            .unwrap();
        let rows = storage
            .get_verification_history("2025-01-01T00:00:00Z")
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].date, "2026-01-01");
        assert_eq!(rows[0].passed, 2);
        assert_eq!(rows[0].failed, 1);
    }

    #[test]
    fn probe_verification_history_marked_pass_counts_as_neither_passed_nor_failed() {
        let storage = in_memory_storage();
        storage
            .save_verification_run(
                "2026-01-02T00:00:00Z",
                Some(r#"{"steps":[],"noChecks":"no-examined-changes"}"#),
                true,
                None,
            )
            .unwrap();
        storage
            .save_verification_run("2026-01-02T00:00:01Z", Some(r#"{"steps":[]}"#), true, None)
            .unwrap();
        let rows = storage
            .get_verification_history("2025-01-01T00:00:00Z")
            .unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].date, "2026-01-02");
        assert_eq!(rows[0].passed, 1);
        assert_eq!(rows[0].failed, 0);
    }

    #[test]
    fn probe_verification_history_omits_a_date_with_only_marked_runs() {
        let storage = in_memory_storage();
        storage
            .save_verification_run(
                "2026-01-03T00:00:00Z",
                Some(r#"{"steps":[],"noChecks":"no-examined-changes"}"#),
                true,
                None,
            )
            .unwrap();
        let rows = storage
            .get_verification_history("2025-01-01T00:00:00Z")
            .unwrap();
        assert!(rows.iter().all(|row| row.date != "2026-01-03"), "{rows:?}");
    }

    #[test]
    fn get_verification_run_no_checks_reads_the_marker() {
        let storage = in_memory_storage();
        let marked = storage
            .save_verification_run(
                "2026-01-01T00:00:00Z",
                Some(r#"{"steps":[],"noChecks":"documents-only"}"#),
                true,
                None,
            )
            .unwrap();
        assert_eq!(
            storage.get_verification_run_no_checks(marked).unwrap(),
            Some("documents-only".to_string())
        );
        let unmarked = storage
            .save_verification_run("2026-01-01T00:00:01Z", Some(r#"{"steps":[]}"#), true, None)
            .unwrap();
        assert_eq!(
            storage.get_verification_run_no_checks(unmarked).unwrap(),
            None
        );
        let no_plan = storage
            .save_verification_run("2026-01-01T00:00:02Z", None, true, None)
            .unwrap();
        assert_eq!(
            storage.get_verification_run_no_checks(no_plan).unwrap(),
            None
        );
        assert_eq!(
            storage.get_verification_run_no_checks(999_999).unwrap(),
            None
        );
    }

    #[test]
    fn history_counts_ignore_a_marker_text_inside_a_step_command_and_keep_failures() {
        let storage = in_memory_storage();
        storage
            .save_verification_run(
                "2026-01-04T00:00:00Z",
                Some(
                    r#"{"steps":[{"command":"echo noChecks","timeout_secs":60,"description":"step text only","shell":false}],"refused":false}"#,
                ),
                true,
                None,
            )
            .unwrap();
        storage
            .save_verification_run(
                "2026-01-04T00:00:01Z",
                Some(r#"{"steps":[],"noChecks":"no-examined-changes"}"#),
                false,
                None,
            )
            .unwrap();
        let rows = storage
            .get_verification_history("2025-01-01T00:00:00Z")
            .unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].date, "2026-01-04");
        assert_eq!(rows[0].passed, 1);
        assert_eq!(rows[0].failed, 1);
    }

    #[test]
    fn latest_runs_for_health_walks_past_consecutive_marked_runs() {
        let storage = in_memory_storage();
        let older = storage
            .save_verification_run("2026-01-05T00:00:00Z", Some(r#"{"steps":[]}"#), true, None)
            .unwrap();
        storage
            .save_verification_run(
                "2026-01-05T00:00:01Z",
                Some(r#"{"steps":[],"noChecks":"documents-only"}"#),
                true,
                None,
            )
            .unwrap();
        let latest = storage
            .save_verification_run(
                "2026-01-05T00:00:02Z",
                Some(r#"{"steps":[],"noChecks":"no-examined-changes"}"#),
                true,
                None,
            )
            .unwrap();
        let runs = storage
            .get_latest_verification_runs_for_health()
            .unwrap()
            .unwrap();
        assert_eq!(runs.latest.0, latest);
        assert_eq!(runs.latest_marker.as_deref(), Some("no-examined-changes"));
        let checked = runs.checked.expect("older checked run");
        assert_eq!(checked.0, older);
        assert_eq!(checked.1, "2026-01-05T00:00:00Z");
        assert!(checked.2);
    }

    #[test]
    fn latest_runs_for_health_never_marks_a_failure_or_a_step_text() {
        let failing = in_memory_storage();
        let failed_id = failing
            .save_verification_run(
                "2026-01-06T00:00:00Z",
                Some(r#"{"steps":[],"noChecks":"no-examined-changes"}"#),
                false,
                None,
            )
            .unwrap();
        let runs = failing
            .get_latest_verification_runs_for_health()
            .unwrap()
            .unwrap();
        assert_eq!(runs.latest.0, failed_id);
        assert_eq!(runs.latest_marker, None);
        assert_eq!(runs.checked.map(|run| run.0), Some(failed_id));

        let stepping = in_memory_storage();
        let step_id = stepping
            .save_verification_run(
                "2026-01-06T00:00:01Z",
                Some(
                    r#"{"steps":[{"command":"echo noChecks","timeout_secs":60,"description":"step text only","shell":false}],"refused":false}"#,
                ),
                true,
                None,
            )
            .unwrap();
        let runs = stepping
            .get_latest_verification_runs_for_health()
            .unwrap()
            .unwrap();
        assert_eq!(runs.latest.0, step_id);
        assert_eq!(runs.latest_marker, None);
        assert_eq!(runs.checked.map(|run| run.0), Some(step_id));
    }
}
