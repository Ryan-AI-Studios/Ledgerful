use crate::change_evidence::pack_store::capture_budget::CaptureBudget;
use crate::change_evidence::pack_store::capture_db::QualifiedCaptureStorage;
use crate::commands::CommandError;
use crate::config::model::Config;
use crate::exec::ExecutionResult;
use crate::impact::packet::ImpactPacket;
use crate::output::human::print_verify_result;
use crate::output::verification::{
    format_verify_step_ok, format_verify_step_start, should_emit_verify_step_progress,
};
use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use crate::state::storage::verification::{
    CaptureUnavailable, PreparedExecutedAttempt, VerificationCaptureCommit,
};
use crate::verify::plan::{VerificationPlan, VerificationStep};
use crate::verify::results::{VerificationReport, VerificationResult, write_verify_report};
use crate::verify::runner::{
    ExecutionMode, StepExecution, VERIFY_STEP_TIMEOUT_EXIT_CODE, execute_step_outcome,
    execute_step_outcome_metered, prepare_manual_step, prepare_rule_step,
};
use crate::verify::runner_evidence::{self, RunnerStep, StepObservation};
use chrono::Utc;
use miette::Result;
use std::path::PathBuf;
use tracing::{info, warn};

pub struct VerificationContext {
    pub layout: Layout,
    pub current_dir: PathBuf,
    pub config: Config,
    pub packet: Option<ImpactPacket>,
    pub storage: Option<StorageManager>,
    pub no_predict: bool,
    pub explain: bool,
    pub health: bool,
    pub warnings: Vec<String>,
    /// When true, suppress human `println!` progress (e.g. `verify --json`).
    pub suppress_human_output: bool,
    /// When true, emit per-step SUCCESS lines, plan banner chatter, and
    /// progress `info!`. Quiet success (default) keeps FAILURE lines only.
    /// Independent of `suppress_human_output` — never set suppress from `!verbose`.
    pub verbose: bool,
    /// 0699: the "no checks ran" reason for this run, set by the caller before the run; the engine drops it unless no step ran and nothing failed.
    pub no_checks: Option<String>,
    /// 0722: what this run covers, set by the caller and saved with the report.
    pub coverage: Option<crate::verify::run_coverage::RunCoverage>,
}

impl VerificationContext {
    pub fn new(
        layout: Layout,
        current_dir: PathBuf,
        config: Config,
        no_predict: bool,
        explain: bool,
        health: bool,
    ) -> Self {
        Self {
            layout,
            current_dir,
            config,
            packet: None,
            storage: None,
            no_predict,
            explain,
            health,
            warnings: Vec::new(),
            suppress_human_output: false,
            verbose: false,
            no_checks: None,
            coverage: None,
        }
    }

    pub fn add_warning(&mut self, warning: String) {
        self.warnings.push(warning);
    }
}

/// Check whether `cargo nextest` is available on PATH.
pub fn probe_nextest() -> bool {
    std::process::Command::new("cargo")
        .args(["nextest", "--version"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[path = "execution_origin.rs"]
mod execution_origin;
use execution_origin::ExecutionCollector;
pub(crate) use execution_origin::{ExecutionTerminal, MAX_CAPTURE_POSITIONS};

/// Awaiting the caller's actual postflight revision/scope proof. The returned
/// writer owns the original qualified attempt when that proof succeeds.
pub(crate) type ExecutePostflight<'call, 'scope> = dyn FnOnce(
        &Layout,
        &CompletedExecution<'_>,
    ) -> std::result::Result<
        (QualifiedCaptureStorage<'scope>, PreparedExecutedAttempt),
        CaptureUnavailable,
    > + 'call;

pub(crate) struct CompletedExecution<'a> {
    report: VerificationReport,
    terminal: Option<ExecutionTerminal>,
    capture_commit: Option<VerificationCaptureCommit>,
    steps: &'a [VerificationStep],
    scope: crate::verify::plan::VerifyScope,
    manual_requested: bool,
    observations: Vec<Option<StepObservation>>,
}

impl<'a> CompletedExecution<'a> {
    pub(crate) fn report(&self) -> &VerificationReport {
        &self.report
    }
    pub(crate) fn observations(&self) -> &[Option<StepObservation>] {
        &self.observations
    }
    pub(crate) fn steps(&self) -> &'a [VerificationStep] {
        self.steps
    }
    pub(crate) fn scope(&self) -> crate::verify::plan::VerifyScope {
        self.scope
    }

    pub(crate) fn manual_requested(&self) -> bool {
        self.manual_requested
    }

    pub(crate) fn terminal(&self) -> Option<&ExecutionTerminal> {
        self.terminal.as_ref()
    }
    pub(crate) fn capture_commit(&self) -> Option<VerificationCaptureCommit> {
        self.capture_commit
    }

    pub(crate) fn add_suggestions(
        &mut self,
        suggestions: Vec<crate::verify::suggestions::Suggestion>,
    ) {
        self.report.suggested_actions = suggestions;
    }
}

#[cfg(test)]
impl CompletedExecution<'static> {
    pub(crate) fn for_storage_test(report: VerificationReport) -> Self {
        let mut collector = ExecutionCollector::new(report.results.len());
        for (position, result) in report.results.iter().enumerate() {
            collector.record_finished(position, result);
        }
        Self {
            report,
            terminal: Some(collector.complete()),
            capture_commit: None,
            steps: &[],
            scope: crate::verify::plan::VerifyScope::Full,
            manual_requested: true,
            observations: Vec::new(),
        }
    }
}

pub struct VerifyEngine;

impl VerifyEngine {
    pub fn execute(
        ctx: &mut VerificationContext,
        plan: Option<VerificationPlan>,
        steps: &[VerificationStep],
        manual_requested: bool,
        tx_id: Option<String>,
    ) -> Result<VerificationReport> {
        Self::execute_with_scope(
            ctx,
            plan,
            steps,
            manual_requested,
            tx_id,
            crate::verify::plan::VerifyScope::Full,
        )
    }

    pub fn execute_with_scope(
        ctx: &mut VerificationContext,
        plan: Option<VerificationPlan>,
        steps: &[VerificationStep],
        manual_requested: bool,
        tx_id: Option<String>,
        scope: crate::verify::plan::VerifyScope,
    ) -> Result<VerificationReport> {
        Self::execute_collecting(
            ctx,
            plan,
            steps,
            manual_requested,
            tx_id,
            scope,
            false,
            None,
            None,
        )
        .map(|execution| execution.report)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn execute_collecting<'a>(
        ctx: &mut VerificationContext,
        plan: Option<VerificationPlan>,
        steps: &'a [VerificationStep],
        manual_requested: bool,
        tx_id: Option<String>,
        scope: crate::verify::plan::VerifyScope,
        capture: bool,
        postflight: Option<Box<ExecutePostflight<'_, '_>>>,
        capture_budget: Option<(&CaptureBudget, &std::path::Path)>,
    ) -> Result<CompletedExecution<'a>> {
        let mut capture =
            (capture || postflight.is_some()).then(|| ExecutionCollector::new(steps.len()));
        let mut persisted_results = Vec::new();
        let mut overall_success = true;
        let policy = ctx.config.verify.effective_process_policy();
        // Empty steps: loop body never runs — no [1/0] product lines.
        let n = steps.len();
        let report_gate = runner_evidence::applies(manual_requested, scope, plan.as_ref());
        let mut observations: Vec<Option<StepObservation>> = Vec::new();
        let mut invocation: Option<runner_evidence::ReportInvocation> = None;
        let mut runner_steps: Vec<Option<RunnerStep>> = if report_gate {
            let mut all = Vec::with_capacity(n);
            for step in steps {
                all.push(prepare_rule_step(
                    step,
                    ctx.config.verify.allow_shell_steps,
                    &policy,
                )?);
            }
            let items: Vec<(&str, &str, &[String])> = all
                .iter()
                .map(|p| {
                    (
                        p.display_command.as_str(),
                        p.executable.as_str(),
                        if p.execution_mode == ExecutionMode::Direct {
                            p.args.as_slice()
                        } else {
                            &[][..]
                        },
                    )
                })
                .collect();
            runner_evidence::preflight_runner_steps(&items).map_err(CommandError::Verify)?
        } else {
            Vec::new()
        };
        runner_evidence::pin_installs(&mut runner_steps, ctx.layout.root.as_std_path());

        for (idx, step) in steps.iter().enumerate() {
            let i = idx + 1;
            let prepared = if manual_requested {
                prepare_manual_step(step)
            } else {
                prepare_rule_step(step, ctx.config.verify.allow_shell_steps, &policy)?
            };
            let runner_step: Option<&RunnerStep> = runner_steps.get(idx).and_then(|s| s.as_ref());
            let mut run_args = prepared.args.clone();
            if let Some(step) = runner_step {
                let launch = std::env::current_dir().map_err(|error| {
                    CommandError::Verify(format!(
                        "could not read the working folder before starting {}: {error}",
                        step.kind.display
                    ))
                })?;
                runner_evidence::recheck_before_spawn(step, ctx.layout.root.as_std_path(), &launch)
                    .map_err(CommandError::Verify)?;
                if invocation.is_none() {
                    invocation = Some(
                        runner_evidence::ReportInvocation::create(
                            &launch,
                            ctx.layout.root.as_std_path(),
                        )
                        .map_err(CommandError::Verify)?,
                    );
                }
                if let Some(inv) = invocation.as_mut() {
                    inv.prepare_step(&mut run_args, step)
                        .map_err(CommandError::Verify)?;
                }
            }

            // Product step-start progress (0148): greppable `[i/n] Running:` on
            // human path only — never under --json. Not tracing::info! so 0154
            // cannot strip it.
            if should_emit_verify_step_progress(ctx.suppress_human_output) {
                println!(
                    "{}",
                    format_verify_step_start(i, n, &prepared.display_command)
                );
            }

            // Progress INFO must not hit stderr under machine mode (`verify --json`)
            // or quiet (non-verbose) success path. Structural subscriber filter also
            // raises normal_layer to WARN under --json; demote here so even a
            // misconfigured RUST_LOG cannot reintroduce the line. Never reuse
            // suppress_human_output for quiet-success (that would kill FAILURE).
            if ctx.suppress_human_output || !ctx.verbose {
                tracing::debug!(
                    "Running verification command via {:?}: {}",
                    prepared.execution_mode,
                    prepared.display_command
                );
            } else {
                info!(
                    "Running verification command via {:?}: {}",
                    prepared.execution_mode, prepared.display_command
                );
            }

            // Local fast-path speed lever: enable incremental compilation for
            // warm rebuilds. Only on the fast convenience scope; never in CI or
            // on the authoritative full scope. Mutually exclusive with sccache
            // (which requires CARGO_INCREMENTAL=0), so this is only set when
            // no RUSTC_WRAPPER is present.
            let has_rustc_wrapper = std::env::var("RUSTC_WRAPPER").is_ok();
            let mut command = std::process::Command::new(&prepared.executable);
            command.args(&run_args);
            if should_enable_incremental(
                scope,
                &prepared.display_command,
                is_ci(),
                has_rustc_wrapper,
            ) {
                command.env("CARGO_INCREMENTAL", "1");
            }

            let outcome = match capture_budget {
                Some(budget) => {
                    execute_step_outcome_metered(&prepared, &policy, Some(command), Some(budget))
                }
                None => execute_step_outcome(&prepared, &policy, Some(command)),
            };
            match outcome? {
                StepExecution::Finished(mut result) => {
                    let observation = match (runner_step, &invocation) {
                        (Some(step), Some(inv)) => {
                            runner_evidence::finish_step(step, inv, &mut result)
                        }
                        _ => None,
                    };
                    let shown = match &observation {
                        Some(seen) if result.exit_code == 0 => {
                            format!("{}; {}", prepared.display_command, seen.clause())
                        }
                        _ => prepared.display_command.clone(),
                    };
                    // Product step-done (0148 matrix):
                    // - default pass: compact ok + elapsed (no SUCCESS banner)
                    // - verbose pass: SUCCESS via print_verify_result (no compact ok)
                    // - fail (default or verbose): FAILURE via print_verify_result
                    // - json: never println
                    if should_emit_verify_step_progress(ctx.suppress_human_output) {
                        if result.exit_code == 0 && !ctx.verbose {
                            println!(
                                "{}",
                                format_verify_step_ok(
                                    i,
                                    n,
                                    &prepared.display_command,
                                    result.duration
                                )
                            );
                        }
                        if result.exit_code != 0 || ctx.verbose {
                            print_verify_result(&shown, step.timeout_secs, &result, ctx.verbose);
                        }
                    }

                    let report_result = Self::to_report_result(&prepared.display_command, &result);
                    if report_result.exit_code != 0 {
                        overall_success = false;
                    }
                    if let Some(capture) = &mut capture {
                        capture.record_finished(idx, &report_result);
                    }
                    persisted_results.push(report_result);
                    observations.push(observation);
                }
                StepExecution::TimedOut { timeout, message } => {
                    overall_success = false;
                    let stderr_summary = Self::truncate_summary(&message);
                    let truncated = stderr_summary.chars().count() < message.chars().count();
                    let report_result = VerificationResult {
                        command: prepared.display_command.clone(),
                        exit_code: VERIFY_STEP_TIMEOUT_EXIT_CODE,
                        duration_ms: timeout.as_millis() as u64,
                        stdout_summary: String::new(),
                        stderr_summary,
                        truncated,
                        timestamp: Utc::now().to_rfc3339(),
                    };
                    if let Some(capture) = &mut capture {
                        capture.record_timeout(idx, &report_result);
                    }
                    persisted_results.push(report_result);
                    observations.push(None);
                    eprintln!("{message}");
                    break;
                }
            }
        }

        let mut report = VerificationReport::new(plan, persisted_results.clone())
            .with_warnings(ctx.warnings.clone())
            .with_tx_id(tx_id);
        report.overall_pass = overall_success;
        report.no_checks = crate::verify::no_checks::marker_for_run(
            ctx.no_checks.as_deref(),
            report.results.len(),
            overall_success,
        );
        report.coverage = ctx.coverage.clone();

        write_verify_report(&ctx.layout, &report)?;
        let mut execution = CompletedExecution {
            report,
            terminal: capture.map(ExecutionCollector::complete),
            capture_commit: None,
            steps,
            scope,
            manual_requested,
            observations,
        };

        if let Some(prove) = postflight {
            let result = match execution.terminal() {
                Some(terminal) if terminal.is_consistent() => prove(&ctx.layout, &execution),
                _ => Err(CaptureUnavailable::InvalidOrigin),
            };
            execution.capture_commit = Some(match result {
                Ok((storage, attempt)) => match storage.write_executed(&execution, attempt) {
                    Ok(commit) => commit,
                    Err(reason) => {
                        Self::persist_verify_report(&ctx.layout, execution.report());
                        VerificationCaptureCommit::Unavailable(reason)
                    }
                },
                Err(reason) => {
                    Self::persist_verify_report(&ctx.layout, execution.report());
                    VerificationCaptureCommit::Unavailable(reason)
                }
            });
        } else {
            Self::persist_verify_report(&ctx.layout, execution.report());
        }

        Self::record_semantic_test_outcomes(
            &ctx.layout,
            &Some(ctx.config.clone()),
            &ctx.packet,
            &persisted_results,
        );

        Ok(execution)
    }

    fn to_report_result(command: &str, result: &ExecutionResult) -> VerificationResult {
        VerificationResult {
            command: command.to_string(),
            exit_code: result.exit_code,
            duration_ms: result.duration.as_millis() as u64,
            stdout_summary: Self::truncate_summary(&result.stdout),
            stderr_summary: Self::truncate_summary(&result.stderr),
            truncated: result.truncated,
            timestamp: Utc::now().to_rfc3339(),
        }
    }

    fn truncate_summary(output: &str) -> String {
        output.chars().take(500).collect()
    }

    fn persist_verify_report(layout: &Layout, report: &VerificationReport) {
        let Ok(mut storage) = StorageManager::init_with_layout(layout) else {
            warn!("Could not initialize SQLite for verification report persistence");
            return;
        };

        if let Err(e) = storage.get_connection_mut().execute("BEGIN IMMEDIATE", []) {
            warn!("Failed to begin transaction for verification results: {e}");
            return;
        }

        let plan_json = report.plan_json_for_storage();

        let Ok(run_id) = storage.save_verification_run(
            &report.timestamp,
            plan_json.as_deref(),
            report.overall_pass,
            report.tx_id.as_deref(),
        ) else {
            warn!("Failed to persist verification run metadata");
            let _ = storage.get_connection_mut().execute("ROLLBACK", []);
            return;
        };

        for result in &report.results {
            if let Err(err) = storage.save_verification_result(
                run_id,
                &result.command,
                result.exit_code,
                result.duration_ms,
                result.truncated,
                report.tx_id.as_deref(),
            ) {
                warn!("Failed to persist verification result: {err}");
                let _ = storage.get_connection_mut().execute("ROLLBACK", []);
                return;
            }
        }

        if let Err(e) = storage.get_connection_mut().execute("COMMIT", []) {
            warn!("Failed to commit transaction for verification results: {e}");
        }
    }

    fn record_semantic_test_outcomes(
        layout: &Layout,
        config: &Option<crate::config::model::Config>,
        packet: &Option<crate::impact::packet::ImpactPacket>,
        results: &[VerificationResult],
    ) {
        let (Some(config), Some(packet)) = (config, packet) else {
            return;
        };

        let Ok(storage) = StorageManager::init_with_layout(layout) else {
            warn!("Failed to open storage for semantic test outcome recording");
            return;
        };

        let diff_text = crate::verify::semantic_predictor::build_diff_text(packet);
        let diff_summary: String = diff_text.chars().take(200).collect();
        let commit_hash = packet.head_hash.clone().unwrap_or_default();

        // Bayesian join (0140): store canonical step key in test_file so
        // extract_dataset / apply_probability_ordering share identity with
        // scoped nextest argv variants. Leave verification_results raw.
        let outcomes: Vec<crate::verify::semantic_predictor::TestOutcome> = results
            .iter()
            .map(|r| crate::verify::semantic_predictor::TestOutcome {
                test_name: r.command.clone(),
                test_file: crate::verify::probability::verify_step_key(&r.command),
                commit_hash: commit_hash.clone(),
                status: if r.exit_code == 0 {
                    crate::verify::semantic_predictor::TestStatus::Passed
                } else {
                    crate::verify::semantic_predictor::TestStatus::Failed
                },
                duration_ms: r.duration_ms,
                diff_summary: diff_summary.clone(),
            })
            .collect();

        if let Err(e) = crate::verify::semantic_predictor::record_test_outcomes(
            storage.get_connection(),
            &config.local_model,
            &outcomes,
            &diff_text,
        ) {
            warn!("Failed to record test outcomes for semantic prediction: {e}");
        }
    }
}

fn is_ci() -> bool {
    // Most CI systems set CI=true, but some use CI=1, CI=yes, or just CI=
    // (present but empty). Any presence of the variable indicates CI.
    std::env::var("CI").is_ok()
}

/// Deterministic helper for the fast-path `CARGO_INCREMENTAL=1` decision.
/// Kept pure so unit tests don't depend on ambient environment variables.
fn should_enable_incremental(
    scope: crate::verify::plan::VerifyScope,
    display_command: &str,
    is_ci: bool,
    has_rustc_wrapper: bool,
) -> bool {
    scope.is_fast() && !is_ci && display_command.starts_with("cargo ") && !has_rustc_wrapper
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_enable_incremental_on_fast_non_ci_cargo() {
        assert!(should_enable_incremental(
            crate::verify::plan::VerifyScope::Fast,
            "cargo clippy --all-targets --all-features",
            false,
            false,
        ));
    }

    #[test]
    fn test_should_not_enable_incremental_on_full_scope() {
        assert!(!should_enable_incremental(
            crate::verify::plan::VerifyScope::Full,
            "cargo clippy --all-targets --all-features",
            false,
            false,
        ));
    }

    #[test]
    fn test_should_not_enable_incremental_in_ci() {
        assert!(!should_enable_incremental(
            crate::verify::plan::VerifyScope::Fast,
            "cargo nextest run --workspace",
            true,
            false,
        ));
    }

    #[test]
    fn test_should_not_enable_incremental_when_sccache_active() {
        assert!(!should_enable_incremental(
            crate::verify::plan::VerifyScope::Fast,
            "cargo nextest run --workspace",
            false,
            true,
        ));
    }

    #[test]
    fn test_should_not_enable_incremental_for_non_cargo_command() {
        assert!(!should_enable_incremental(
            crate::verify::plan::VerifyScope::Fast,
            "ledgerful audit",
            false,
            false,
        ));
    }

    fn temp_verify_ctx() -> (tempfile::TempDir, VerificationContext) {
        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        let ctx = VerificationContext::new(
            layout,
            tmp.path().to_path_buf(),
            Config::default(),
            false,
            false,
            false,
        );
        (tmp, ctx)
    }

    #[test]
    fn engine_timeout_emits_result_and_skips_later_step() {
        let (_tmp, mut ctx) = temp_verify_ctx();
        let (command, basename) = if cfg!(target_os = "windows") {
            ("ping -n 60 127.0.0.1", "ping")
        } else {
            ("sleep 60", "sleep")
        };
        ctx.config
            .verify
            .allowed_commands
            .push(basename.to_string());
        let sentinel = "sentinel-command-not-allowlisted-0408";
        let steps = vec![
            VerificationStep {
                command: command.to_string(),
                timeout_secs: 1,
                description: "sleeper".to_string(),
                shell: false,
                budget_source: None,
            },
            VerificationStep {
                command: sentinel.to_string(),
                timeout_secs: 30,
                description: "must not run".to_string(),
                shell: false,
                budget_source: None,
            },
        ];
        let started = std::time::Instant::now();
        let report = VerifyEngine::execute_with_scope(
            &mut ctx,
            None,
            &steps,
            false,
            None,
            crate::verify::plan::VerifyScope::Full,
        )
        .unwrap();
        // Hang detector only — timeout-fired proof is exit 124 +
        // duration_ms == 1000 + sentinel absent. Must stay well above
        // observed spawn+1s (~15s) and well below ping -n 60 (~59s).
        assert!(
            started.elapsed() < std::time::Duration::from_secs(45),
            "wall clock {:?}",
            started.elapsed()
        );
        assert_eq!(report.results.len(), 1, "{:?}", report.results);
        assert_eq!(report.results[0].exit_code, 124);
        assert_eq!(report.results[0].duration_ms, 1000);
        assert!(
            report.results[0]
                .stderr_summary
                .contains("Step timed out after"),
            "{}",
            report.results[0].stderr_summary
        );
        assert!(
            report.results[0].stderr_summary.contains(command),
            "{}",
            report.results[0].stderr_summary
        );
        let blob = format!("{:?}", report.results);
        assert!(!blob.contains(sentinel), "{blob}");
        assert!(!report.overall_pass);
    }

    #[test]
    fn engine_nonzero_exit_still_runs_next_step() {
        let (_tmp, mut ctx) = temp_verify_ctx();
        let steps = vec![
            VerificationStep {
                command: "git not-a-real-subcommand".to_string(),
                timeout_secs: 30,
                description: "bad git".to_string(),
                shell: false,
                budget_source: None,
            },
            VerificationStep {
                command: "git --version".to_string(),
                timeout_secs: 30,
                description: "git version".to_string(),
                shell: false,
                budget_source: None,
            },
        ];
        let report = VerifyEngine::execute_with_scope(
            &mut ctx,
            None,
            &steps,
            false,
            None,
            crate::verify::plan::VerifyScope::Full,
        )
        .unwrap();
        assert_eq!(report.results.len(), 2, "{:?}", report.results);
        assert_ne!(report.results[0].exit_code, 0);
        assert_eq!(report.results[1].exit_code, 0);
    }

    #[test]
    fn engine_writes_the_marker_for_a_zero_step_run() {
        let (_tmp, mut ctx) = temp_verify_ctx();
        ctx.no_checks = Some("no-examined-changes".to_string());
        let plan = VerificationPlan {
            source: Some(crate::verify::plan::PlanSource::AutoPolicy),
            steps: vec![],
            fallback_reason: None,
            refused: false,
        };
        let report = VerifyEngine::execute_with_scope(
            &mut ctx,
            Some(plan),
            &[],
            false,
            None,
            crate::verify::plan::VerifyScope::Fast,
        )
        .unwrap();
        assert!(report.overall_pass);
        assert_eq!(report.no_checks.as_deref(), Some("no-examined-changes"));
        let latest_path = ctx
            .layout
            .reports_dir()
            .join(crate::verify::results::LATEST_VERIFY_REPORT);
        let latest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(latest_path).unwrap()).unwrap();
        assert_eq!(
            latest.get("noChecks").and_then(|value| value.as_str()),
            Some("no-examined-changes")
        );
        let history_path = ctx
            .layout
            .reports_dir()
            .join(crate::verify::results::VERIFY_HISTORY);
        let history: Vec<serde_json::Value> =
            serde_json::from_str(&std::fs::read_to_string(history_path).unwrap()).unwrap();
        let last = history.last().expect("history row");
        assert_eq!(
            last.get("no_checks").and_then(|value| value.as_str()),
            Some("no-examined-changes")
        );
        assert_eq!(
            last.get("passed").and_then(|value| value.as_bool()),
            Some(true)
        );
        let connection =
            rusqlite::Connection::open(ctx.layout.state_subdir().join("ledger.db").as_std_path())
                .unwrap();
        let (plan_json, overall_pass): (Option<String>, i64) = connection
            .query_row(
                "SELECT plan_json, overall_pass FROM verification_runs ORDER BY id DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            crate::verify::no_checks::marker_from_plan_json(plan_json.as_deref().unwrap_or(""))
                .as_deref(),
            Some("no-examined-changes")
        );
        assert_eq!(overall_pass, 1);
        let result_rows: i64 = connection
            .query_row("SELECT COUNT(*) FROM verification_results", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(result_rows, 0);
    }

    fn command_step(command: String) -> VerificationStep {
        VerificationStep {
            command,
            timeout_secs: 100,
            description: "runner step".to_string(),
            shell: false,
            budget_source: None,
        }
    }

    fn auto_policy_plan(
        steps: &[VerificationStep],
        fallback_reason: Option<&str>,
    ) -> VerificationPlan {
        VerificationPlan {
            source: Some(crate::verify::plan::PlanSource::AutoPolicy),
            steps: steps.to_vec(),
            fallback_reason: fallback_reason.map(str::to_string),
            refused: false,
        }
    }

    fn vitest_node_command(
        file: &str,
        release_index: usize,
        ordinal: u32,
        drop_last: bool,
    ) -> String {
        let mut flags = runner_evidence::vitest_flag_list(
            &runner_evidence::VITEST_RELEASES[release_index],
            ordinal,
        );
        if drop_last {
            flags.pop();
        }
        format!(
            "node {} related {file} {}",
            runner_evidence::VITEST_ENTRY,
            flags.join(" ")
        )
    }

    fn run_fast_engine<'a>(
        ctx: &mut VerificationContext,
        steps: &'a [VerificationStep],
        plan: VerificationPlan,
    ) -> miette::Result<super::CompletedExecution<'a>> {
        VerifyEngine::execute_collecting(
            ctx,
            Some(plan),
            steps,
            false,
            None,
            crate::verify::plan::VerifyScope::Fast,
            false,
            None,
            None,
        )
    }

    #[test]
    fn engine_source_calls_the_runner_evidence_seam_once_per_finished_step() {
        let src = include_str!("engine.rs");
        let prod = src.split("\nmod tests {").next().expect("production body");
        let count = |needle: &str| prod.matches(needle).count();
        for needle in [
            "runner_evidence::applies(",
            "runner_evidence::preflight_runner_steps(",
            "ReportInvocation::create(",
            "prepare_step(",
            "runner_evidence::recheck_before_spawn(",
            "runner_evidence::finish_step(",
        ] {
            assert_eq!(count(needle), 1, "{needle}");
        }
        let position = |needle: &str| {
            prod.find(needle)
                .unwrap_or_else(|| panic!("missing {needle}"))
        };
        let recheck = position("runner_evidence::recheck_before_spawn(");
        let create = position("ReportInvocation::create(");
        let prepare = position("prepare_step(");
        let args = position("command.args(&run_args)");
        assert!(recheck < create);
        assert!(create < prepare);
        assert!(prepare < args);
        assert!(!prod.contains("runner_evidence::recognise("));
        let preflight = position("runner_evidence::preflight_runner_steps(");
        let loop_start = position("for (idx, step) in steps.iter().enumerate()");
        assert!(preflight < loop_start);
        assert!(prod.contains("command.args(&run_args)"));
        assert!(!prod.contains("command.args(&prepared.args)"));
        let finish = position("runner_evidence::finish_step(");
        let report_result = position("to_report_result(&prepared.display_command");
        assert!(finish < report_result);
        assert_eq!(prod.matches("observations.push(").count(), 2);
        assert!(prod.contains("StepExecution::Finished(mut result)"));
    }

    #[test]
    fn engine_refuses_a_malformed_runner_command_before_spawning() {
        let release_index = 1usize;
        let malformed = vitest_node_command("src/a.js", release_index, 1, true);
        let valid = vitest_node_command("src/a.js", release_index, 1, false);
        {
            let (_tmp, mut ctx) = temp_verify_ctx();
            let steps = vec![command_step(malformed.clone())];
            let plan = auto_policy_plan(&steps, None);
            let error = match run_fast_engine(&mut ctx, &steps, plan) {
                Ok(_) => panic!("expected malformed refusal"),
                Err(error) => error,
            };
            let text = format!("{error}");
            assert!(
                text.contains("refusing to start a malformed test-runner step"),
                "{text}"
            );
            assert!(text.contains("not a planned Vitest flag list"), "{text}");
            assert!(
                !ctx.layout
                    .root
                    .as_std_path()
                    .join(".ledgerful/tmp/runner-reports")
                    .exists()
            );
        }
        {
            let (_tmp, mut ctx) = temp_verify_ctx();
            let second_command = vitest_node_command("src/b.js", release_index, 2, true);
            let steps = vec![
                command_step(valid.clone()),
                command_step(second_command.clone()),
            ];
            let plan = auto_policy_plan(&steps, None);
            let error = match run_fast_engine(&mut ctx, &steps, plan) {
                Ok(_) => panic!("expected malformed refusal"),
                Err(error) => error,
            };
            let text = format!("{error}");
            assert!(
                text.contains("refusing to start a malformed test-runner step"),
                "{text}"
            );
            assert!(text.contains("not a planned Vitest flag list"), "{text}");
            assert!(text.contains(second_command.as_str()), "{text}");
            assert!(
                !ctx.layout
                    .root
                    .as_std_path()
                    .join(".ledgerful/tmp/runner-reports")
                    .exists()
            );
        }
        for entry in [
            "node_modules/vitest/./vitest.mjs",
            "node_modules/vitest/dist/cli.js",
            "C:node_modules/vitest/vitest.mjs",
        ] {
            let (_tmp, mut ctx) = temp_verify_ctx();
            let second_command = vitest_node_command("src/b.js", release_index, 2, false).replacen(
                runner_evidence::VITEST_ENTRY,
                &format!("-- {entry}"),
                1,
            );
            let steps = vec![command_step(valid.clone()), command_step(second_command)];
            let plan = auto_policy_plan(&steps, None);
            let error = match run_fast_engine(&mut ctx, &steps, plan) {
                Ok(_) => panic!("expected malformed refusal"),
                Err(error) => error,
            };
            let text = format!("{error}");
            assert!(text.contains("not a planned node command"), "{text}");
            assert!(
                !ctx.layout
                    .root
                    .as_std_path()
                    .join(".ledgerful/tmp/runner-reports")
                    .exists()
            );
        }
        {
            let (_tmp, mut ctx) = temp_verify_ctx();
            let second_command = vitest_node_command("src/b.js", release_index, 1, false);
            let steps = vec![command_step(valid), command_step(second_command)];
            let plan = auto_policy_plan(&steps, None);
            let error = match run_fast_engine(&mut ctx, &steps, plan) {
                Ok(_) => panic!("expected duplicate destination refusal"),
                Err(error) => error,
            };
            let text = format!("{error}");
            assert!(
                text.contains("two steps would write the same test report"),
                "{text}"
            );
            assert!(
                !ctx.layout
                    .root
                    .as_std_path()
                    .join(".ledgerful/tmp/runner-reports")
                    .exists()
            );
        }
    }

    #[cfg(unix)]
    struct CwdGuard {
        previous: PathBuf,
    }

    #[cfg(unix)]
    impl CwdGuard {
        fn set(path: &std::path::Path) -> CwdGuard {
            let previous = std::env::current_dir().expect("current dir");
            std::env::set_current_dir(path).expect("set current dir");
            CwdGuard { previous }
        }
    }

    #[cfg(unix)]
    impl Drop for CwdGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.previous);
        }
    }

    #[cfg(unix)]
    const STAND_IN_SCRIPT: &str = r#"#!/bin/sh
dir=$(dirname "$0")
log="$dir/args.log"
first=1
if [ -s "$log" ]; then
  first=0
fi
printf '%s\n' "$*" >> "$log"
reporter=""
output=""
for arg in "$@"; do
  case "$arg" in
    --reporter=./*) reporter="$arg" ;;
    --outputFile=*) output="$arg" ;;
  esac
done
if [ -n "$reporter" ]; then
  base=${reporter##*/}
  token=${base#reporter-}
  token=${token%.mjs}
  rel=${reporter#--reporter=./}
  reporter_dir=$(dirname "$rel")
  ordinal=${output##*/}
  ordinal=${ordinal#vitest-}
  ordinal=${ordinal%.json}
  src_file=""
  if [ -f "$dir/receipt-$ordinal.json" ]; then
    src_file="$dir/receipt-$ordinal.json"
  elif [ -f "$dir/receipt.json" ]; then
    src_file="$dir/receipt.json"
  fi
  if [ -n "$src_file" ]; then
    sed "s/TOKEN/$token/g" "$src_file" > "$reporter_dir/receipt-$token.json"
  fi
fi
if [ "$first" = "1" ] && [ -f "$dir/install-swap.txt" ]; then
  version=$(cat "$dir/install-swap.txt")
  printf '{"name":"vitest","version":"%s"}\n' "$version" > "node_modules/vitest/package.json"
fi
if [ -n "$output" ]; then
  ordinal=${output##*/}
  ordinal=${ordinal#vitest-}
  ordinal=${ordinal%.json}
  src_file=""
  if [ -f "$dir/report-$ordinal.json" ]; then
    src_file="$dir/report-$ordinal.json"
  elif [ -f "$dir/report.json" ]; then
    src_file="$dir/report.json"
  fi
  if [ -n "$src_file" ]; then
    target=${output#--outputFile=}
    mkdir -p "$(dirname "$target")"
    cp "$src_file" "$target"
  fi
fi
if [ "$first" = "1" ] && [ -f "$dir/settings-write.txt" ]; then
  cp "$dir/settings-write.txt" "vitest.config.ts"
fi
if [ -f "$dir/exit-code.txt" ]; then
  exit "$(cat "$dir/exit-code.txt")"
fi
exit 0
"#;

    #[cfg(unix)]
    struct UnixFixture {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        stand_in: PathBuf,
        bin_dir: PathBuf,
    }

    #[cfg(unix)]
    impl UnixFixture {
        fn new(version: &str) -> UnixFixture {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().to_path_buf();
            let install = root.join("node_modules").join("vitest");
            std::fs::create_dir_all(&install).unwrap();
            std::fs::write(
                install.join("package.json"),
                format!("{{\"name\":\"vitest\",\"version\":\"{version}\"}}\n"),
            )
            .unwrap();
            std::fs::write(install.join("vitest.mjs"), "// x\n").unwrap();
            if version == "4.1.12" {
                std::fs::write(root.join("vitest.config.ts"), "export default {};\n").unwrap();
            }
            let bin_dir = root.join("standin-bin");
            std::fs::create_dir_all(&bin_dir).unwrap();
            // The step check judges `node` commands, so the stand-in has that name.
            let stand_in = bin_dir.join("node");
            std::fs::write(&stand_in, STAND_IN_SCRIPT).unwrap();
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&stand_in).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&stand_in, permissions).unwrap();
            UnixFixture {
                _tmp: tmp,
                root,
                stand_in,
                bin_dir,
            }
        }

        fn ctx(&self) -> VerificationContext {
            let root_utf8 = camino::Utf8Path::from_path(&self.root).expect("utf8 root");
            let layout = Layout::new(root_utf8);
            let mut ctx = VerificationContext::new(
                layout,
                self.root.clone(),
                Config::default(),
                false,
                false,
                false,
            );
            ctx.config.verify.allowed_commands.push("node".to_string());
            ctx
        }

        fn step(&self, file: &str, release_index: usize, ordinal: u32) -> VerificationStep {
            let flags = runner_evidence::vitest_flag_list(
                &runner_evidence::VITEST_RELEASES[release_index],
                ordinal,
            );
            let command = format!(
                "{} {} related {} {}",
                self.stand_in.display(),
                runner_evidence::VITEST_ENTRY,
                file,
                flags.join(" ")
            );
            command_step(command)
        }

        fn step_without_reporter(
            &self,
            file: &str,
            release_index: usize,
            ordinal: u32,
        ) -> VerificationStep {
            let mut flags = runner_evidence::vitest_flag_list(
                &runner_evidence::VITEST_RELEASES[release_index],
                ordinal,
            );
            flags.pop();
            let command = format!(
                "{} {} related {} {}",
                self.stand_in.display(),
                runner_evidence::VITEST_ENTRY,
                file,
                flags.join(" ")
            );
            command_step(command)
        }

        fn set_beside(&self, name: &str, body: Option<String>) {
            let path = self.bin_dir.join(name);
            match body {
                Some(text) => std::fs::write(&path, text).unwrap(),
                None => {
                    if path.exists() {
                        std::fs::remove_file(&path).unwrap();
                    }
                }
            }
        }

        fn log(&self) -> String {
            std::fs::read_to_string(self.bin_dir.join("args.log")).unwrap_or_default()
        }

        fn log_lines(&self) -> Vec<String> {
            self.log()
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(str::to_string)
                .collect()
        }

        fn reports_parent(&self) -> PathBuf {
            self.root.join(".ledgerful/tmp/runner-reports")
        }

        fn assert_reports_parent_empty(&self) {
            let parent = self.reports_parent();
            assert!(
                !parent.exists() || std::fs::read_dir(&parent).unwrap().next().is_none(),
                "{parent:?} must hold no entry"
            );
        }
    }

    #[cfg(unix)]
    fn good_receipt_template(version: &str) -> String {
        format!(
            "{{\"schema\":1,\"token\":\"TOKEN\",\"version\":\"{version}\",\"configuredReplay\":false,\"stateReplay\":false,\"typecheck\":false,\"fsModuleCache\":false}}\n"
        )
    }

    #[cfg(unix)]
    fn assertion_list(passed: u64, failed: u64, pending: u64, todo: u64) -> String {
        [
            ("passed", passed),
            ("failed", failed),
            ("skipped", pending),
            ("todo", todo),
        ]
        .into_iter()
        .flat_map(|(status, count)| {
            let entry = format!("{{\"title\":\"t\",\"status\":\"{status}\"}}");
            std::iter::repeat_n(entry, count.min(9) as usize)
        })
        .collect::<Vec<_>>()
        .join(",")
    }

    #[cfg(unix)]
    fn report_template(passed: u64, failed: u64, pending: u64, todo: u64) -> String {
        let list = assertion_list(passed, failed, pending, todo);
        let files = if list.is_empty() {
            "[]".to_string()
        } else {
            format!(
                "[{{\"name\":\"x\",\"status\":\"passed\",\"assertionResults\":[{list}],\"message\":\"\"}}]"
            )
        };
        let total = passed + failed + pending + todo;
        format!(
            "{{\"numTotalTestSuites\":1,\"numPassedTestSuites\":1,\"numFailedTestSuites\":0,\"numPendingTestSuites\":0,\"numTotalTests\":{total},\"numPassedTests\":{passed},\"numFailedTests\":{failed},\"numPendingTests\":{pending},\"numTodoTests\":{todo},\"success\":true,\"testResults\":{files}}}"
        )
    }

    #[cfg(unix)]
    fn logged_arg_value(log: &str, prefix: &str) -> String {
        log.split_whitespace()
            .find(|arg| arg.starts_with(prefix))
            .map(|arg| arg[prefix.len()..].to_string())
            .unwrap_or_else(|| panic!("no logged argument with prefix {prefix:?} in {log:?}"))
    }

    #[cfg(unix)]
    #[test]
    fn engine_runner_steps_end_to_end_with_a_stand_in_program() {
        {
            let fixture = UnixFixture::new("5.1.2");
            let _cwd = CwdGuard::set(&fixture.root);
            fixture.set_beside("report-1.json", Some(report_template(3, 0, 0, 0)));
            fixture.set_beside("receipt.json", Some(good_receipt_template("5.1.2")));
            let steps = vec![fixture.step("src/a.js", 1, 1)];
            let plan = auto_policy_plan(&steps, None);
            let mut ctx = fixture.ctx();
            let execution = run_fast_engine(&mut ctx, &steps, plan).unwrap();
            assert!(execution.report().overall_pass);
            assert_eq!(execution.observations().len(), 1);
            assert_eq!(
                execution.observations()[0],
                Some(StepObservation {
                    counts: runner_evidence::TestCounts {
                        passed: 3,
                        failed: 0,
                        pending: 0,
                        todo: 0,
                    }
                })
            );
            let log = fixture.log();
            let destination = logged_arg_value(&log, runner_evidence::OUTPUT_FILE_FLAG);
            assert!(
                destination.starts_with(".ledgerful/tmp/runner-reports/"),
                "{destination}"
            );
            assert!(destination.ends_with("/vitest-1.json"), "{destination}");
            assert_ne!(destination, ".ledgerful/tmp/runner-reports/vitest-1.json");
            let reporter_arg = logged_arg_value(&log, runner_evidence::REPORTER_FLAG);
            assert!(
                reporter_arg.starts_with(".ledgerful/tmp/runner-reports/"),
                "{reporter_arg}"
            );
            let (destination_folder, _) = destination.rsplit_once('/').unwrap();
            let (reporter_folder, reporter_file) = reporter_arg.rsplit_once('/').unwrap();
            assert_eq!(reporter_folder, destination_folder);
            let token = reporter_file
                .strip_prefix("reporter-")
                .and_then(|rest| rest.strip_suffix(".mjs"))
                .expect("reporter token");
            assert_eq!(token.len(), 32);
            assert!(
                token
                    .chars()
                    .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
            );
            fixture.assert_reports_parent_empty();
        }
        {
            let fixture = UnixFixture::new("5.1.2");
            let _cwd = CwdGuard::set(&fixture.root);
            fixture.set_beside("report.json", Some(report_template(0, 0, 2, 0)));
            fixture.set_beside("receipt.json", Some(good_receipt_template("5.1.2")));
            let steps = vec![fixture.step("src/a.js", 1, 1)];
            let plan = auto_policy_plan(&steps, None);
            let mut ctx = fixture.ctx();
            let execution = run_fast_engine(&mut ctx, &steps, plan).unwrap();
            assert!(!execution.report().overall_pass);
            assert_eq!(execution.report().results[0].exit_code, 125);
            assert!(
                execution.report().results[0]
                    .stderr_summary
                    .starts_with("Could not verify: Vitest ran no tests for this step"),
                "{}",
                execution.report().results[0].stderr_summary
            );
            assert!(execution.observations()[0].is_none());
            fixture.assert_reports_parent_empty();
        }
        {
            let fixture = UnixFixture::new("5.1.2");
            let _cwd = CwdGuard::set(&fixture.root);
            fixture.set_beside("report-1.json", Some(report_template(3, 0, 0, 0)));
            fixture.set_beside("report-2.json", Some(report_template(0, 0, 2, 0)));
            fixture.set_beside("receipt.json", Some(good_receipt_template("5.1.2")));
            let steps = vec![
                fixture.step("src/a.js", 1, 1),
                fixture.step("src/b.js", 1, 2),
            ];
            let plan = auto_policy_plan(&steps, None);
            let mut ctx = fixture.ctx();
            let execution = run_fast_engine(&mut ctx, &steps, plan).unwrap();
            assert_eq!(execution.report().results.len(), 2);
            assert_eq!(execution.report().results[0].exit_code, 0);
            assert_eq!(execution.report().results[1].exit_code, 125);
            assert!(!execution.report().overall_pass);
            let lines = fixture.log_lines();
            assert_eq!(lines.len(), 2, "{lines:?}");
            assert!(lines[0].contains("related src/a.js"), "{lines:?}");
            assert!(lines[1].contains("related src/b.js"), "{lines:?}");
            assert_eq!(execution.observations().len(), 2);
            assert_eq!(
                execution.observations()[0],
                Some(StepObservation {
                    counts: runner_evidence::TestCounts {
                        passed: 3,
                        failed: 0,
                        pending: 0,
                        todo: 0,
                    }
                })
            );
            assert!(execution.observations()[1].is_none());
            fixture.assert_reports_parent_empty();
        }
        {
            let fixture = UnixFixture::new("5.1.2");
            let _cwd = CwdGuard::set(&fixture.root);
            fixture.set_beside("report.json", Some(report_template(3, 0, 0, 0)));
            fixture.set_beside("receipt.json", Some(good_receipt_template("5.1.2")));
            fixture.set_beside("exit-code.txt", Some("125".to_string()));
            let steps = vec![fixture.step("src/a.js", 1, 1)];
            let plan = auto_policy_plan(&steps, None);
            let mut ctx = fixture.ctx();
            let execution = run_fast_engine(&mut ctx, &steps, plan).unwrap();
            assert_eq!(execution.report().results[0].exit_code, 125);
            assert!(
                !execution.report().results[0]
                    .stderr_summary
                    .contains("Could not verify"),
                "{}",
                execution.report().results[0].stderr_summary
            );
            assert!(execution.observations()[0].is_none());
            fixture.assert_reports_parent_empty();
        }
        {
            let fixture = UnixFixture::new("5.1.2");
            std::fs::create_dir_all(fixture.root.join("src")).unwrap();
            let _cwd = CwdGuard::set(&fixture.root.join("src"));
            let steps = vec![fixture.step("src/a.js", 1, 1)];
            let plan = auto_policy_plan(&steps, None);
            let mut ctx = fixture.ctx();
            let error = match run_fast_engine(&mut ctx, &steps, plan) {
                Ok(_) => panic!("expected cwd refusal"),
                Err(error) => error,
            };
            let text = format!("{error}");
            assert!(text.contains("not from the repository root"), "{text}");
            assert!(!fixture.bin_dir.join("args.log").exists());
            assert!(!fixture.reports_parent().exists());
        }
        {
            let fixture = UnixFixture::new("5.1.2");
            let _cwd = CwdGuard::set(&fixture.root);
            let planted = report_template(9, 0, 0, 0);
            let planted_path = fixture.reports_parent().join("vitest-1.json");
            std::fs::create_dir_all(fixture.reports_parent()).unwrap();
            std::fs::write(&planted_path, &planted).unwrap();
            fixture.set_beside("receipt.json", Some(good_receipt_template("5.1.2")));
            let steps = vec![fixture.step("src/a.js", 1, 1)];
            let plan = auto_policy_plan(&steps, None);
            let mut ctx = fixture.ctx();
            let execution = run_fast_engine(&mut ctx, &steps, plan).unwrap();
            assert_eq!(execution.report().results[0].exit_code, 125);
            let summary = &execution.report().results[0].stderr_summary;
            assert!(
                summary.starts_with(
                    "Could not verify: Vitest wrote no test report at .ledgerful/tmp/runner-reports/"
                ),
                "{summary}"
            );
            assert!(summary.contains("/vitest-1.json"), "{summary}");
            assert_eq!(std::fs::read_to_string(&planted_path).unwrap(), planted);
        }
        {
            let fixture = UnixFixture::new("5.1.2");
            let _cwd = CwdGuard::set(&fixture.root);
            let steps = vec![
                fixture.step("src/a.js", 1, 1),
                fixture.step_without_reporter("src/b.js", 1, 2),
            ];
            let plan = auto_policy_plan(&steps, None);
            let mut ctx = fixture.ctx();
            let error = match run_fast_engine(&mut ctx, &steps, plan) {
                Ok(_) => panic!("expected malformed refusal"),
                Err(error) => error,
            };
            let text = format!("{error}");
            assert!(
                text.contains("refusing to start a malformed test-runner step"),
                "{text}"
            );
            assert!(!fixture.bin_dir.join("args.log").exists());
            assert!(!fixture.reports_parent().exists());
        }
        {
            let fixture = UnixFixture::new("5.1.2");
            let _cwd = CwdGuard::set(&fixture.root);
            fixture.set_beside("report.json", Some(report_template(3, 0, 0, 0)));
            fixture.set_beside("receipt.json", Some(good_receipt_template("5.1.2")));
            fixture.set_beside(
                "settings-write.txt",
                Some("export default { test: { mergeReports: \"blobs\" } };\n".to_string()),
            );
            let steps = vec![
                fixture.step("src/a.js", 1, 1),
                fixture.step("src/b.js", 1, 2),
            ];
            let plan = auto_policy_plan(&steps, None);
            let mut ctx = fixture.ctx();
            let error = match run_fast_engine(&mut ctx, &steps, plan) {
                Ok(_) => panic!("expected settings refusal"),
                Err(error) => error,
            };
            let text = format!("{error}");
            assert!(
                text.contains("the project changed after planning"),
                "{text}"
            );
            assert!(text.contains("mentions `mergeReports`"), "{text}");
            assert_eq!(fixture.log_lines().len(), 1);
            fixture.assert_reports_parent_empty();
        }
        {
            let fixture = UnixFixture::new("5.1.2");
            let _cwd = CwdGuard::set(&fixture.root);
            fixture.set_beside("report.json", Some(report_template(3, 0, 0, 0)));
            fixture.set_beside("receipt.json", Some(good_receipt_template("5.1.2")));
            fixture.set_beside(
                "settings-write.txt",
                Some("export default {};\n".to_string()),
            );
            let steps = vec![
                fixture.step("src/a.js", 1, 1),
                fixture.step("src/b.js", 1, 2),
            ];
            let plan = auto_policy_plan(&steps, None);
            let mut ctx = fixture.ctx();
            let execution = run_fast_engine(&mut ctx, &steps, plan).unwrap();
            assert!(execution.report().overall_pass);
            assert_eq!(fixture.log_lines().len(), 2);
            fixture.assert_reports_parent_empty();
        }
        {
            let fixture = UnixFixture::new("5.1.2");
            let _cwd = CwdGuard::set(&fixture.root);
            fixture.set_beside("report.json", Some(report_template(3, 0, 0, 0)));
            fixture.set_beside("receipt.json", Some(good_receipt_template("5.1.2")));
            fixture.set_beside("install-swap.txt", Some("4.1.12\n".to_string()));
            let steps = vec![
                fixture.step("src/a.js", 1, 1),
                fixture.step("src/b.js", 1, 2),
            ];
            let plan = auto_policy_plan(&steps, None);
            let mut ctx = fixture.ctx();
            let error = match run_fast_engine(&mut ctx, &steps, plan) {
                Ok(_) => panic!("expected release change refusal"),
                Err(error) => error,
            };
            let text = format!("{error}");
            assert!(
                text.contains("the project changed after planning"),
                "{text}"
            );
            assert!(
                text.contains("the installed Vitest is 4.1.12; this step was planned for 5.1.2"),
                "{text}"
            );
            assert_eq!(fixture.log_lines().len(), 1);
            fixture.assert_reports_parent_empty();
        }
        {
            let fixture = UnixFixture::new("5.1.2");
            let _cwd = CwdGuard::set(&fixture.root);
            fixture.set_beside("report.json", Some(report_template(3, 0, 0, 0)));
            fixture.set_beside("receipt.json", Some(good_receipt_template("5.1.2")));
            fixture.set_beside("install-swap.txt", Some("5.1.3\n".to_string()));
            let steps = vec![
                fixture.step("src/a.js", 1, 1),
                fixture.step("src/b.js", 1, 2),
            ];
            let plan = auto_policy_plan(&steps, None);
            let mut ctx = fixture.ctx();
            let error = match run_fast_engine(&mut ctx, &steps, plan) {
                Ok(_) => panic!("expected unsupported release refusal"),
                Err(error) => error,
            };
            let text = format!("{error}");
            assert!(
                text.contains("the project changed after planning"),
                "{text}"
            );
            assert!(text.contains("5.1.3"), "{text}");
            assert_eq!(fixture.log_lines().len(), 1);
        }
        {
            let fixture = UnixFixture::new("4.1.12");
            let _cwd = CwdGuard::set(&fixture.root);
            fixture.set_beside("report.json", Some(report_template(3, 0, 0, 0)));
            fixture.set_beside("receipt.json", Some(good_receipt_template("4.1.12")));
            fixture.set_beside("install-swap.txt", Some("5.1.2\n".to_string()));
            let steps = vec![
                fixture.step("src/a.js", 0, 1),
                fixture.step("src/b.js", 0, 2),
            ];
            let plan = auto_policy_plan(&steps, None);
            let mut ctx = fixture.ctx();
            let error = match run_fast_engine(&mut ctx, &steps, plan) {
                Ok(_) => panic!("expected release change refusal"),
                Err(error) => error,
            };
            let text = format!("{error}");
            assert!(
                text.contains("the project changed after planning"),
                "{text}"
            );
            assert!(
                text.contains("the installed Vitest is 5.1.2; this step was planned for 4.1.12"),
                "{text}"
            );
            assert_eq!(fixture.log_lines().len(), 1);
        }
        {
            let fixture = UnixFixture::new("5.1.2");
            let _cwd = CwdGuard::set(&fixture.root);
            let steps = vec![
                fixture.step("src/a.js", 1, 1),
                fixture.step_without_reporter("src/b.js", 1, 2),
            ];
            let plan = auto_policy_plan(&steps, Some("shared infrastructure touched"));
            let mut ctx = fixture.ctx();
            let execution = run_fast_engine(&mut ctx, &steps, plan).unwrap();
            assert!(execution.report().overall_pass);
            let one = format!(
                "{} related src/a.js {}",
                runner_evidence::VITEST_ENTRY,
                runner_evidence::vitest_flag_list(&runner_evidence::VITEST_RELEASES[1], 1)
                    .join(" ")
            );
            let mut flags_two =
                runner_evidence::vitest_flag_list(&runner_evidence::VITEST_RELEASES[1], 2);
            flags_two.pop();
            let two = format!(
                "{} related src/b.js {}",
                runner_evidence::VITEST_ENTRY,
                flags_two.join(" ")
            );
            assert_eq!(fixture.log_lines(), vec![one, two]);
            assert!(!fixture.reports_parent().exists());
        }
        {
            let fixture = UnixFixture::new("5.1.2");
            let _cwd = CwdGuard::set(&fixture.root);
            fixture.set_beside("report.json", Some(report_template(3, 0, 0, 0)));
            fixture.set_beside("receipt.json", Some(good_receipt_template("5.1.2")));
            let steps = vec![
                fixture.step("src/a.js", 1, 1),
                fixture.step("src/b.js", 0, 2),
            ];
            let plan = auto_policy_plan(&steps, None);
            let mut ctx = fixture.ctx();
            let error = match run_fast_engine(&mut ctx, &steps, plan) {
                Ok(_) => panic!("expected planned release refusal"),
                Err(error) => error,
            };
            let text = format!("{error}");
            assert!(text.contains("this step was planned for 4.1.12"), "{text}");
            assert_eq!(fixture.log_lines().len(), 1);
            fixture.assert_reports_parent_empty();
        }
        {
            let fixture = UnixFixture::new("5.1.2");
            let _cwd = CwdGuard::set(&fixture.root);
            fixture.set_beside("report.json", Some(report_template(3, 0, 0, 0)));
            let replay = good_receipt_template("5.1.2")
                .replace("\"configuredReplay\":false", "\"configuredReplay\":true");
            fixture.set_beside("receipt.json", Some(replay));
            let steps = vec![fixture.step("src/a.js", 1, 1)];
            let plan = auto_policy_plan(&steps, None);
            let mut ctx = fixture.ctx();
            let execution = run_fast_engine(&mut ctx, &steps, plan).unwrap();
            assert_eq!(execution.report().results[0].exit_code, 125);
            assert!(
                execution.report().results[0]
                    .stderr_summary
                    .starts_with("Could not verify: Vitest replayed saved results"),
                "{}",
                execution.report().results[0].stderr_summary
            );
            fixture.assert_reports_parent_empty();
        }
    }
}
