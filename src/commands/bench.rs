//! Live CLI workload harness (`ledgerful bench`).
//!
//! Two directories: the parent stays on the engine checkout (sha gate);
//! the child is `current_exe()` plus `-C <fixture>`. Not `timings`, not
//! `criterion`. Child rows never enter `command_timings`.

use crate::cli::args::{BenchCliArgs, BenchWorkload};
use crate::commands::perf_budget;
use crate::exec::grouped::{GroupedProcessError, spawn_wait_grouped_captured};
use crate::state::layout::{LEDGERFUL_STATE_DIR_ENV, Layout};
use crate::state::storage::timings::percentile_sorted;
use camino::Utf8Path;
use miette::{IntoDiagnostic, Result, miette};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// Child wall budget per sample (spec §5.3).
const CHILD_TIMEOUT: Duration = Duration::from_secs(120);
const CHILD_MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const KIND_WORKLOAD_BENCH: &str = "workloadBench";
const KIND_COMPARE: &str = "workloadBenchCompare";
const SCHEMA_VERSION: u32 = 1;
/// Process-tree memory sampling interval for the peak-RSS diagnostic.
/// Widened from 100 ms to 250 ms after the first local baseline: a full
/// `ProcessesToUpdate::All` memory refresh costs ~6 ms on this host, so a
/// 100 ms tick consumed 5-6 % of a long sample's wall time and failed the
/// plan's per-sample refresh-cost acceptance (5 % of p50).
const SAMPLER_TICK: Duration = Duration::from_millis(250);
/// First sampling interval, shorter than `SAMPLER_TICK`.
///
/// The sampler starts before the child is spawned, so a fast workload can start
/// and finish inside one 250 ms interval and never be observed (it then reports
/// `peakRssBytes: null`, i.e. no coverage). A 25 ms first look catches those
/// children; every later interval keeps the wider, cheaper tick.
const FIRST_SAMPLER_TICK: Duration = Duration::from_millis(25);
/// How many short looks to try before falling back to `SAMPLER_TICK`.
///
/// A single short look is not enough: if the child is not visible yet at 25 ms
/// (process creation, Job Object assignment, AV jitter), the next wait would jump
/// straight to 250 ms and a ~192 ms workload could finish unobserved. Four looks
/// cover 25/50/75/100 ms; after a process has been seen, or after the cap, the
/// steady tick applies, so a long workload pays at most one extra refresh.
const MAX_FIRST_LOOKS: u64 = 4;
/// Maximum descendant depth the process-tree walk traverses (root is depth 0).
const MAX_TREE_DEPTH: usize = 32;
/// Throwaway child config home, relative to the engine root.
const CHILD_HOME_REL: &str = "output/bench/child-home";
/// The seven live ambient budget overrides a measured child must not inherit.
const CHILD_ENV_BUDGET_OVERRIDES: [&str; 7] = [
    "LEDGERFUL_HISTORY_BUDGET_SECS",
    "LEDGERFUL_PROSPECTIVE_BUDGET_SECS",
    "LEDGERFUL_REVIEW_BUDGET_SECS",
    "LEDGERFUL_HOTSPOTS_OVERALL_BUDGET_SECS",
    "LEDGERFUL_AUDIT_OVERALL_BUDGET_SECS",
    "LEDGERFUL_DEPLOY_OVERALL_BUDGET_SECS",
    "LEDGERFUL_BRIDGE_EXPORT_OVERALL_BUDGET_SECS",
];

pub fn execute_bench(args: BenchCliArgs) -> Result<()> {
    if !args.compare.is_empty() {
        return execute_compare(&args);
    }
    if !args.check.is_empty() {
        return execute_check(&args);
    }
    let fixture = args
        .fixture
        .as_ref()
        .ok_or_else(|| miette!("--fixture PATH is required unless --compare or --check"))?;
    execute_run(&args, fixture)
}

fn execute_run(args: &BenchCliArgs, fixture: &Path) -> Result<()> {
    let layout = crate::commands::helpers::get_layout_or_cwd_if_not_git()?;
    let embed = env!("LEDGERFUL_GIT_SHA");
    let git_head = git_short_head(layout.root.as_std_path())?;
    if !sha_matches(embed, &git_head) {
        return Err(miette!(
            "bench sha gate refused: embed {embed} != engine HEAD {git_head} (or embed is unknown)"
        ));
    }

    let engine_canon = dunce::canonicalize(layout.root.as_std_path()).into_diagnostic()?;
    let fixture_canon = dunce::canonicalize(fixture).into_diagnostic()?;
    if fixture_canon == engine_canon {
        return Err(miette!(
            "--fixture must not be the engine checkout (refusing wipe of engine .ledgerful)"
        ));
    }
    if !fixture_canon.join(".git").exists() {
        return Err(miette!(
            "--fixture must be a git repository (missing .git): {}",
            fixture.display()
        ));
    }

    // Legitimate: re-exec this sha-gated binary as the fixture child.
    // nosemgrep: rust.lang.security.current-exe.current-exe
    let exe = std::env::current_exe().into_diagnostic()?;
    let (fixture_id, fixture_files) = fixture_id_and_files(&fixture_canon)?;
    let provenance = fixture_provenance(&fixture_canon)?;
    let config_home = prepare_child_config_home(&engine_canon)?;

    // Resolve and validate both output paths before the untimed warm setup, so a
    // bad `--rss-trace` path fails fast instead of after a 120 s index. Relative
    // paths follow `--output`: they resolve against the engine root, not the CWD.
    let output_path = resolve_output_path(
        args.output.as_deref(),
        layout.root.as_std_path(),
        embed,
        args.workload.as_str(),
    );
    let rss_trace_path = args.rss_trace.as_deref().map(|requested| {
        if requested.is_absolute() {
            requested.to_path_buf()
        } else {
            layout.root.as_std_path().join(requested)
        }
    });
    if let Some(trace) = rss_trace_path.as_deref() {
        if reject_drive_relative(trace) || reject_drive_relative(&output_path) {
            return Err(miette!(
                "path resolution is ambiguous for a Windows drive-relative path (e.g. `C:out.json`); use an absolute or engine-relative path"
            ));
        }
        if same_path(trace, output_path.as_path()) {
            return Err(miette!(
                "--rss-trace and --output must differ; writing both would overwrite the trace with the receipt"
            ));
        }
        RssTraceWriter::create(trace, std::process::id())?;
    }

    // Warm runs separate setup, first process and steady state.
    let mut setup_ms: Option<i64> = None;
    let mut warmup_ms: Option<i64> = None;
    if args.workload.expects_setup() {
        ensure_warm_state_tree(&fixture_canon)?;
        setup_ms = Some(run_untimed_child(
            &exe,
            &fixture_canon,
            &config_home,
            BenchWorkload::IndexCold,
        )?);
        warmup_ms = Some(run_untimed_child(
            &exe,
            &fixture_canon,
            &config_home,
            args.workload,
        )?);
    }

    let mut samples_ms: Vec<i64> = Vec::with_capacity(args.runs as usize);
    let mut observed_ms: Vec<i64> = Vec::with_capacity(args.runs as usize);
    let mut peak_rss_bytes: Option<u64> = None;
    let mut rss_ticks: u64 = 0;
    let mut rss_measured_samples: u64 = 0;
    let mut sampler_wall_us: u64 = 0;

    // Opt-in diagnostic: the header was written before warm setup; each timed
    // sample appends its rows. Nothing here reaches the receipt.
    let rss_trace = rss_trace_path.as_deref();

    for sample_index in 0..args.runs {
        if !args.workload.expects_setup() {
            prepare_cold_fixture(&fixture_canon, &engine_canon)?;
        }
        let cmd = child_command(&exe, &fixture_canon, &config_home, args.workload);
        // Sampled only for timed samples: an untimed setup index would become a
        // fast command's peak.
        let sampler = match rss_trace {
            Some(path) => MemorySampler::start_traced(std::process::id(), sample_index, path)?,
            None => MemorySampler::start(std::process::id()),
        };
        let started = Instant::now();
        let outcome = spawn_wait_grouped_captured(cmd, CHILD_TIMEOUT, CHILD_MAX_OUTPUT_BYTES);
        // Capture the sample clock the instant the child wait returns, before
        // the sampler is stopped/joined, so a join sleep cannot inflate it.
        let (ms, sample) = finish_sample(started, sampler)?;
        match outcome {
            Ok(captured) => {
                if captured.truncated {
                    return Err(miette!(
                        "bench child output exceeded the {CHILD_MAX_OUTPUT_BYTES}-byte capture cap; \
                         no workloadBench JSON written"
                    ));
                }
                if !captured.status.success() {
                    eprint!("{}", captured.stderr);
                    let _ = io::stderr().flush();
                    return Err(miette!(
                        "bench child exited non-zero; no workloadBench JSON written"
                    ));
                }
                if let Some(marker) =
                    partial_marker(args.workload, &captured.stdout, &captured.stderr)?
                {
                    eprint!("{}", captured.stderr);
                    let _ = io::stderr().flush();
                    return Err(miette!(
                        "bench child emitted a bounded partial ({marker}); no workloadBench JSON written"
                    ));
                }
                samples_ms.push(ms);
                observed_ms.push(ms);
                rss_ticks += sample.ticks;
                sampler_wall_us = sampler_wall_us.saturating_add(sample.wall_us);
                if let Some(peak) = sample.peak_bytes {
                    rss_measured_samples += 1;
                    peak_rss_bytes = Some(peak_rss_bytes.map_or(peak, |seen: u64| seen.max(peak)));
                }
            }
            Err(GroupedProcessError::Timeout {
                timeout,
                detail,
                stderr,
            }) => {
                eprint!("{stderr}");
                let _ = io::stderr().flush();
                return Err(miette!(
                    "bench child timed out after {timeout:?} ({detail}); no workloadBench JSON written"
                ));
            }
            Err(err) => {
                return Err(miette!("bench child spawn failed: {err}"));
            }
        }
    }

    samples_ms.sort_unstable();
    let n = samples_ms.len();
    let p50 = percentile_sorted(&samples_ms, 50);
    let p95 = percentile_sorted(&samples_ms, 95);
    let os = os_name();
    let target_triple = env!("TARGET");
    let comparable = n >= 3;
    let sampler_wall_ms = sampler_wall_us / 1_000;
    let report = WorkloadBenchReport {
        schema_version: SCHEMA_VERSION,
        kind: KIND_WORKLOAD_BENCH,
        workload: args.workload.as_str(),
        build_sha: embed,
        git_head: git_head.as_str(),
        n,
        samples_ms: &samples_ms,
        observed_ms: &observed_ms,
        p50_ms: p50,
        p95_ms: p95,
        start_state: args.workload.start_state(),
        fixture_id: fixture_id.as_str(),
        fixture_files,
        fixture_commits: provenance.commits,
        fixture_root_commit: provenance.root_commit.as_deref(),
        child_args: args.workload.child_args(),
        host_class: args.host_class.as_str(),
        peak_rss_bytes,
        rss_ticks,
        rss_measured_samples,
        sampler_wall_ms,
        setup_ms,
        warmup_ms,
        os,
        target_triple,
        comparable,
    };

    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent).into_diagnostic()?;
    }
    let json = serde_json::to_string_pretty(&report).into_diagnostic()?;
    fs::write(&output_path, format!("{json}\n")).into_diagnostic()?;

    if args.json {
        println!("{json}");
    } else {
        print_human_run(&report, &output_path);
    }
    Ok(())
}

/// Build the isolated child command: no ambient state dir, no operator config,
/// offline, and none of the seven inherited budget overrides.
fn child_command(
    exe: &Path,
    fixture_canon: &Path,
    config_home: &Path,
    workload: BenchWorkload,
) -> Command {
    let mut cmd = Command::new(exe);
    cmd.arg("-C")
        .arg(fixture_canon)
        .args(workload.child_args())
        .stdin(Stdio::null())
        .env_remove(LEDGERFUL_STATE_DIR_ENV)
        .env("LEDGERFUL_NO_NETWORK", "1")
        .env("LEDGERFUL_CONFIG_HOME", config_home);
    for name in CHILD_ENV_BUDGET_OVERRIDES {
        cmd.env_remove(name);
    }
    cmd
}

/// Throwaway config home shared by every child of this engine.
///
/// The path shape is load-bearing: `is_self_timing_enabled()` reads
/// `<CONFIG_HOME>/config.toml` while `load_user_config()` reads
/// `<CONFIG_HOME>.parent()/.ledgerful/config.toml`; only a `.../.ledgerful`
/// value makes both readers resolve the same file.
fn prepare_child_config_home(engine_root: &Path) -> Result<PathBuf> {
    let config_home = engine_root.join(CHILD_HOME_REL).join(".ledgerful");
    fs::create_dir_all(&config_home).into_diagnostic()?;
    fs::write(config_home.join("config.toml"), "self_timing = false\n").into_diagnostic()?;
    Ok(config_home)
}

/// Create only the empty state tree on a fresh clone (never wipe warm state).
fn ensure_warm_state_tree(fixture_canon: &Path) -> Result<()> {
    if fixture_canon.join(".ledgerful").join("state").is_dir() {
        return Ok(());
    }
    let root = Utf8Path::from_path(fixture_canon)
        .ok_or_else(|| miette!("fixture path is not UTF-8: {}", fixture_canon.display()))?;
    Layout::new(root).ensure_state_tree()
}

/// Run one untimed child (setup `index` or the workload warmup); returns ms.
fn run_untimed_child(
    exe: &Path,
    fixture_canon: &Path,
    config_home: &Path,
    workload: BenchWorkload,
) -> Result<i64> {
    let cmd = child_command(exe, fixture_canon, config_home, workload);
    let started = Instant::now();
    let captured = spawn_wait_grouped_captured(cmd, CHILD_TIMEOUT, CHILD_MAX_OUTPUT_BYTES)
        .map_err(|err| {
            miette!(
                "bench setup/warmup child failed for {}: {err}",
                workload.as_str()
            )
        })?;
    let ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    if captured.truncated {
        return Err(miette!(
            "bench setup/warmup child output exceeded the {CHILD_MAX_OUTPUT_BYTES}-byte capture cap"
        ));
    }
    if !captured.status.success() {
        eprint!("{}", captured.stderr);
        let _ = io::stderr().flush();
        return Err(miette!(
            "bench setup/warmup child exited non-zero for {}; no workloadBench JSON written",
            workload.as_str()
        ));
    }
    Ok(ms)
}

/// A bounded partial must never be timed as complete work.
fn partial_marker(
    workload: BenchWorkload,
    stdout: &str,
    stderr: &str,
) -> Result<Option<&'static str>> {
    if stderr.contains("stopped: overall budget") {
        return Ok(Some("stderr: stopped: overall budget"));
    }
    if stderr.contains("history walk stopped (budget)") {
        return Ok(Some("stderr: history walk stopped (budget)"));
    }
    if stderr.contains("history walk stopped (cancelled)") {
        return Ok(Some("stderr: history walk stopped (cancelled)"));
    }
    if stderr.contains("history walk truncated") {
        return Ok(Some("stderr: history walk truncated"));
    }
    if !workload.emits_json() {
        return Ok(None);
    }
    let trimmed = stdout.trim();
    let value: serde_json::Value = serde_json::from_str(trimmed).map_err(|err| {
        miette!(
            "bench child stdout is not a JSON packet for --json workload {}: {err}",
            workload.as_str()
        )
    })?;
    // Top-level `status` is inspected only for `change-context`, which renders a
    // bounded partial as `not_ready`. `review` nests `status` under `blast`/`tests`
    // and those must never be read as a packet status.
    if workload == BenchWorkload::ContextWarm
        && value.get("status").and_then(serde_json::Value::as_str) == Some("not_ready")
    {
        return Ok(Some("status: not_ready"));
    }
    if let Some(stop) = completeness_stop(value.get("completeness")) {
        return Ok(Some(stop));
    }
    for key in ["blast", "tests"] {
        if let Some(stop) = value
            .get(key)
            .and_then(|nested| nested.get("completeness"))
            .and_then(|c| completeness_stop(Some(c)))
        {
            return Ok(Some(stop));
        }
    }
    Ok(None)
}

fn completeness_stop(completeness: Option<&serde_json::Value>) -> Option<&'static str> {
    match completeness?.get("stop")?.as_str()? {
        "budget" => Some("completeness.stop: budget"),
        "cancelled" => Some("completeness.stop: cancelled"),
        "error" => Some("completeness.stop: error"),
        _ => None,
    }
}

/// Per-timed-sample process-tree working-set sampler (100 ms ticks, mem only).
struct MemorySampler {
    stop_tx: mpsc::Sender<()>,
    handle: Option<std::thread::JoinHandle<Result<SamplerSample>>>,
    stop_delay: Duration,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct SamplerSample {
    peak_bytes: Option<u64>,
    ticks: u64,
    /// Wall time inside refreshes, in microseconds. Accumulated in micros so a
    /// sub-millisecond refresh is not truncated to zero per tick.
    wall_us: u64,
}

/// One traced descendant observation.
///
/// Diagnostic only: rows are written to the `--rss-trace` file and never reach
/// the `workloadBench` JSON, so enabling tracing cannot move a budget or a
/// receipt field. `name` is the OS process name (empty when the platform does
/// not expose one), which is what makes a 2.5 GB peak attributable to a binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct RssTraceRow {
    sample: u32,
    tick: u64,
    pid: u32,
    ppid: Option<u32>,
    name: String,
    /// Command line, or the executable path when the command line is not
    /// readable (empty when neither is). Best-effort identification only:
    /// `sysinfo` caches per pid, so a recycled pid can still show a stale value.
    cmd: String,
    rss_bytes: u64,
    /// Process start time (epoch seconds) as the platform reports it. Recorded so
    /// a reader can audit an accepted parent edge; 0 means "not reported".
    start_time: u64,
}

/// Header written once when a trace file is created, so a reader can tell a
/// truncated trace from a run that never sampled.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RssTraceHeader {
    kind: &'static str,
    schema_version: u32,
    root_pid: u32,
    tick_ms: u64,
}

/// Append-only JSONL sink for `RssTraceRow`.
///
/// Deliberately unbuffered: a trace exists to explain a peak that may OOM or
/// SIGKILL the process, so a row buffered in userspace is a row lost at exactly
/// the wrong moment. Each row is serialized to one buffer and written with a
/// single `write_all`, which also means a half-written JSON object can never be
/// flushed as a partial line.
struct RssTraceWriter {
    file: fs::File,
}

impl RssTraceWriter {
    /// Create `path`, truncating any previous trace, and write the header.
    fn create(path: &Path, root_pid: u32) -> Result<()> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent).into_diagnostic()?;
        }
        let file = fs::File::create(path).into_diagnostic()?;
        let mut writer = Self { file };
        let header = RssTraceHeader {
            kind: "rssTrace",
            schema_version: 1,
            root_pid,
            tick_ms: u64::try_from(SAMPLER_TICK.as_millis()).unwrap_or(u64::MAX),
        };
        writer.write_json_line(&header)?;
        writer.flush()
    }

    /// Open `path` for appending one sample's rows.
    fn open_append(path: &Path) -> Result<Self> {
        let file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .into_diagnostic()?;
        Ok(Self { file })
    }

    /// Test seam: wrap an arbitrary handle (e.g. a read-only file) so the
    /// error path can be exercised without a full disk.
    #[cfg(test)]
    fn from_file(file: fs::File) -> Self {
        Self { file }
    }

    fn write_row(&mut self, row: &RssTraceRow) -> Result<()> {
        self.write_json_line(row)
    }

    fn write_json_line<T: Serialize>(&mut self, value: &T) -> Result<()> {
        let mut line = serde_json::to_vec(value).into_diagnostic()?;
        line.push(b'\n');
        self.file.write_all(&line).into_diagnostic()
    }

    /// Production never needs a flush (writes go straight to the OS), but the
    /// sampler still calls it so a future buffering change cannot lose rows
    /// silently.
    fn flush(&mut self) -> Result<()> {
        self.file.flush().into_diagnostic()
    }
}

impl MemorySampler {
    fn start(root_pid: u32) -> Self {
        Self::start_with_delay(root_pid, Duration::ZERO)
    }

    /// Start sampling and append this sample's rows to an existing trace file.
    ///
    /// Only used when the caller passed `--rss-trace`; the measured
    /// `SamplerSample` is produced by the same `observe_tick` path as an
    /// untraced sample, so the trace cannot change `peakRssBytes`, `rssTicks`
    /// or `samplerWallMs`.
    fn start_traced(root_pid: u32, sample_index: u32, path: &Path) -> Result<Self> {
        let writer = RssTraceWriter::open_append(path)?;
        Ok(Self::start_with_trace(
            root_pid,
            Duration::ZERO,
            Some((sample_index, writer)),
        ))
    }

    /// `stop_delay` is a test seam: production always passes zero. It simulates
    /// a slow sampler stop so a test can prove the join wait is excluded from
    /// the sample clock.
    fn start_with_delay(root_pid: u32, stop_delay: Duration) -> Self {
        Self::start_with_trace(root_pid, stop_delay, None)
    }

    fn start_with_trace(
        root_pid: u32,
        stop_delay: Duration,
        trace: Option<(u32, RssTraceWriter)>,
    ) -> Self {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let handle = std::thread::spawn(move || -> Result<SamplerSample> {
            let (sample_index, mut trace) = match trace {
                Some((index, writer)) => (index, Some(writer)),
                None => (0, None),
            };
            let mut system = System::new();
            let mut sample = SamplerSample::default();
            let mut tick: u64 = 0;
            loop {
                let interval = sampler_interval(tick, sample.ticks);
                match stop_rx.recv_timeout(interval) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                tick = tick.saturating_add(1);
                let refresh_started = Instant::now();
                // The measured refresh stays memory-only: command lines are
                // diagnostic and must not inflate `samplerWallMs`.
                system.refresh_processes_specifics(
                    ProcessesToUpdate::All,
                    true,
                    ProcessRefreshKind::nothing().with_memory(),
                );
                sample.wall_us = sample.wall_us.saturating_add(
                    u64::try_from(refresh_started.elapsed().as_micros()).unwrap_or(u64::MAX),
                );
                // One pass: the tree rows and the start times that validate
                // their parent edges. Windows recycles pids and keeps the
                // inherited parent id, so `ppid` alone can invent a descendant.
                let mut rows = Vec::with_capacity(system.processes().len());
                let mut starts = BTreeMap::new();
                for (pid, process) in system.processes() {
                    let id = pid.as_u32();
                    rows.push((
                        id,
                        process.parent().map(|parent| parent.as_u32()),
                        process.memory(),
                    ));
                    starts.insert(id, process.start_time());
                }
                #[cfg(windows)]
                let start_of = |pid: u32| match precise_start_time(pid) {
                    Some(ticks) => StartTime::Precise(ticks),
                    None => match starts.get(&pid).copied().unwrap_or(0) {
                        0 => StartTime::Unknown,
                        secs => StartTime::CoarseSec(secs),
                    },
                };
                #[cfg(not(windows))]
                let start_of = |pid: u32| match starts.get(&pid).copied().unwrap_or(0) {
                    0 => StartTime::Unknown,
                    secs => StartTime::CoarseSec(secs),
                };
                let counted = walk_descendants(&rows, &start_of, root_pid);
                // Labels are resolved for the counted pids only, after the timed
                // refresh, so tracing cannot move `samplerWallMs`.
                if trace.is_some() && !counted.is_empty() {
                    let pids = counted
                        .iter()
                        .map(|(pid, _, _)| Pid::from_u32(*pid))
                        .collect::<Vec<_>>();
                    system.refresh_processes_specifics(
                        ProcessesToUpdate::Some(&pids),
                        false,
                        ProcessRefreshKind::nothing()
                            .with_cmd(UpdateKind::OnlyIfNotSet)
                            .with_exe(UpdateKind::OnlyIfNotSet),
                    );
                }
                // Names are resolved lazily and only for counted pids, so an
                // untraced run does no extra work and a traced run does not
                // allocate a name for every process on the host.
                let name_of = |pid: u32| {
                    system
                        .process(Pid::from_u32(pid))
                        .map(|process| process.name().to_string_lossy().into_owned())
                        .unwrap_or_default()
                };
                let cmd_of = |pid: u32| {
                    let Some(process) = system.process(Pid::from_u32(pid)) else {
                        return String::new();
                    };
                    if process.cmd().is_empty() {
                        process
                            .exe()
                            .map(|exe| exe.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    } else {
                        process
                            .cmd()
                            .iter()
                            .map(|arg| arg.to_string_lossy())
                            .collect::<Vec<_>>()
                            .join(" ")
                    }
                };
                observe_tick(
                    TickObservation {
                        counted: &counted,
                        starts: &starts,
                        sample_index,
                        tick,
                    },
                    &name_of,
                    &cmd_of,
                    &mut sample,
                    trace.as_mut(),
                )?;
            }
            if let Some(writer) = trace.as_mut() {
                writer.flush()?;
            }
            Ok(sample)
        });
        Self {
            stop_tx,
            handle: Some(handle),
            stop_delay,
        }
    }

    fn stop_and_join(mut self) -> Result<SamplerSample> {
        if !self.stop_delay.is_zero() {
            std::thread::sleep(self.stop_delay);
        }
        let _ = self.stop_tx.send(());
        match self.handle.take() {
            Some(handle) => match handle.join() {
                Ok(sample) => sample,
                Err(_) => Err(miette!(
                    "bench memory sampler thread panicked; no workloadBench JSON written"
                )),
            },
            None => Ok(SamplerSample::default()),
        }
    }
}

/// One sampler tick's raw observation, so the fold below stays readable.
struct TickObservation<'a> {
    /// The processes this tick counts, decided by the caller (which owns the
    /// platform-specific creation-time source).
    counted: &'a [(u32, Option<u32>, u64)],
    starts: &'a BTreeMap<u32, u64>,
    sample_index: u32,
    tick: u64,
}

/// Wait before the next observation: a short first look, then the steady tick.
fn sampler_interval(completed_ticks: u64, observed_ticks: u64) -> Duration {
    if observed_ticks == 0 && completed_ticks < MAX_FIRST_LOOKS {
        FIRST_SAMPLER_TICK
    } else {
        SAMPLER_TICK
    }
}

/// Fold one tick's process rows into the measured sample and, when tracing,
/// append one row per counted descendant.
///
/// This is the single place that both the traced and untraced paths go
/// through, which is what makes "the flag cannot change a measured field"
/// testable: `observe_tick__tracing__changes_no_measured_field` runs the same
/// rows through both and compares the resulting `SamplerSample`.
fn observe_tick(
    observed: TickObservation<'_>,
    name_of: &dyn Fn(u32) -> String,
    cmd_of: &dyn Fn(u32) -> String,
    sample: &mut SamplerSample,
    mut trace: Option<&mut RssTraceWriter>,
) -> Result<()> {
    let counted = observed.counted;
    let bytes = counted
        .iter()
        .fold(0_u64, |total, (_, _, memory)| total.saturating_add(*memory));
    // A tick that observed no descendant is not coverage: counting it
    // would break the receipt's `rssTicks == 0 iff rssMeasuredSamples == 0`
    // invariant when a child exits between spawn and the first tick.
    if bytes > 0 {
        sample.ticks += 1;
        sample.peak_bytes = Some(sample.peak_bytes.map_or(bytes, |seen| seen.max(bytes)));
    }
    // Rows are written only for ticks the metric counted, so the trace can never
    // claim coverage that `rssTicks` did not record (a tick whose descendants all
    // report 0 bytes is not coverage).
    if let (true, Some(writer)) = (bytes > 0, trace.as_mut()) {
        for &(pid, ppid, rss_bytes) in counted {
            // Resolved lazily, for counted pids only: a traced run must not pay
            // a name lookup for every unrelated process on the host.
            writer.write_row(&RssTraceRow {
                sample: observed.sample_index,
                tick: observed.tick,
                pid,
                ppid,
                name: name_of(pid),
                cmd: cmd_of(pid),
                rss_bytes,
                start_time: observed.starts.get(&pid).copied().unwrap_or(0),
            })?;
        }
    }
    Ok(())
}

/// Capture the sample clock before joining the sampler. The join wait must
/// never enter the recorded sample duration; a delayed stop is covered by
/// `sample_clock__delayed_sampler_stop__excludes_join_wait`.
fn finish_sample(started: Instant, sampler: MemorySampler) -> Result<(i64, SamplerSample)> {
    let ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    let sample = sampler.stop_and_join()?;
    Ok((ms, sample))
}

/// Reference metric: sum working set for strict descendants of `root`.
///
/// Production folds the same rows in `observe_tick`; tests use this to prove the
/// traced rows and the metric count the same processes.
#[cfg(test)]
fn tree_rss(
    rows: &[(u32, Option<u32>, u64)],
    start_of: &dyn Fn(u32) -> StartTime,
    root: u32,
) -> u64 {
    walk_descendants(rows, start_of, root)
        .iter()
        .fold(0_u64, |total, (_, _, memory)| total.saturating_add(*memory))
}

/// What is known about when a process started.
///
/// `sysinfo` reports whole seconds, `GetProcessTimes` reports 100 ns, and either
/// can be unavailable. Comparing a point against a truncated second would fail
/// a real child that started later in the same second, so a coarse value is
/// treated as the interval it actually represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
// `Precise` is only constructed on Windows (the 100 ns source); the variant is
// still part of the shared interval model the walk and tests use.
#[cfg_attr(not(windows), allow(dead_code))]
enum StartTime {
    /// Not reported (or zero): no ordering constraint.
    Unknown,
    /// Whole epoch seconds, i.e. `[s, s + 1s)`.
    CoarseSec(u64),
    /// Unix-epoch 100 ns ticks, exact.
    Precise(u64),
}

impl StartTime {
    /// Earliest instant this value can represent, in 100 ns ticks.
    fn lower(self) -> u64 {
        match self {
            Self::Unknown => 0,
            Self::CoarseSec(secs) => secs.saturating_mul(10_000_000),
            Self::Precise(ticks) => ticks,
        }
    }

    /// Latest instant this value can represent, in 100 ns ticks.
    fn upper(self) -> u64 {
        match self {
            Self::Unknown => 0,
            Self::CoarseSec(secs) => secs.saturating_mul(10_000_000).saturating_add(9_999_999),
            Self::Precise(ticks) => ticks,
        }
    }
}

/// Whether an ancestor that cannot have started before `parent_lower` can
/// really be the parent of a process described by `child`.
///
/// A child cannot predate its parent. A pid recycled after the real child exited
/// leaves the inherited parent id on an unrelated, older process, which is what
/// made the hosted `doctor-warm` peak ~2.6 GB: the sum had picked up
/// `StartMenuExperienceHost`, `MsMpEng` and other boot-time services.
///
/// Either start time being unknown (0) disables the check rather than dropping a
/// real descendant. Callers must carry the ancestor's lower bound down the walk
/// rather than comparing one hop, or an unknown-start intermediate would erase
/// the bound for everything behind it.
///
/// `start_time` is epoch seconds on Windows and macOS (wall clock) and boot ticks
/// plus a cached boot time on Linux (monotonic). A backward clock step of a full
/// second between two samples could therefore reject a real child there; that is
/// accepted rather than adding slack, because slack would re-admit recently
/// recycled pids.
fn edge_is_possible(parent_lower: u64, child: StartTime) -> bool {
    let child_upper = child.upper();
    // A coarse child is accepted anywhere inside its second, so a real child that
    // started after its parent in the same second is not dropped; a coarse child
    // from an earlier second is still rejected.
    !(parent_lower > 0 && child_upper > 0 && child_upper < parent_lower)
}

/// Creation time used to validate parent edges.
///
/// Windows keeps the inherited parent id, so a pid recycled within the same
/// second looks like a real child when times are compared at 1-second
/// granularity. `GetProcessTimes` reports 100 ns resolution, which separates
/// them; `sysinfo` truncates to seconds.
#[cfg(windows)]
fn precise_start_time(pid: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::{CloseHandle, FALSE, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    /// 100 ns ticks between the Windows epoch (1601-01-01) and the Unix epoch.
    /// `FILETIME` counts from 1601 while `sysinfo::start_time` counts from 1970,
    /// so the value is rebased or the two sources would differ by 369 years.
    const WINDOWS_TO_UNIX_EPOCH_100NS: u64 = 116_444_736_000_000_000;

    // SAFETY: read-only query on a live pid; the handle is closed before return.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
        if handle.is_null() {
            return None;
        }
        let mut creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exit = creation;
        let mut kernel = creation;
        let mut user = creation;
        let ok = GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user);
        CloseHandle(handle);
        if ok == 0 {
            return None;
        }
        let filetime =
            (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
        // A zero/pre-1970 timestamp returns None so the caller falls back rather
        // than comparing across epochs.
        filetime.checked_sub(WINDOWS_TO_UNIX_EPOCH_100NS)
    }
}

/// The rows `tree_rss` counts, in walk order.
///
/// Kept as one traversal so the sum and the trace can never disagree about
/// which processes were counted: the depth cap (`MAX_TREE_DEPTH`) and the cycle
/// guard live here and the sum is a fold over the result.
fn walk_descendants(
    rows: &[(u32, Option<u32>, u64)],
    start_of: &dyn Fn(u32) -> StartTime,
    root: u32,
) -> Vec<(u32, Option<u32>, u64)> {
    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (pid, parent, _) in rows {
        if let Some(parent) = parent {
            children.entry(*parent).or_default().push(*pid);
        }
    }
    let mut seen: BTreeSet<u32> = BTreeSet::new();
    seen.insert(root);
    // `min_start` is the newest start time seen on the path from the root, so an
    // unknown-start intermediate cannot reset the bound for its children (a
    // protected Windows process reports 0 and would otherwise re-admit a
    // boot-time subtree behind it).
    let mut stack = vec![(root, 0_usize, start_of(root).lower())];
    let mut counted = Vec::new();
    while let Some((pid, depth, min_start)) = stack.pop() {
        // Bound the walk: a synthetic or corrupted tree must not traverse
        // without limit. Depth 1 is a direct child; depth 32 is still counted.
        if depth >= MAX_TREE_DEPTH {
            continue;
        }
        if let Some(kids) = children.get(&pid) {
            for kid in kids {
                // A cycle (impossible for real pids, possible for bad data) must
                // not loop forever.
                if seen.insert(*kid) {
                    // A recycled pid leaves the inherited parent id pointing at a
                    // process that started *after* the child. Such an edge cannot
                    // be real, so the subtree behind it is not this run's memory.
                    let kid_start = start_of(*kid);
                    if !edge_is_possible(min_start, kid_start) {
                        continue;
                    }
                    if let Some(row) = rows.iter().find(|(id, _, _)| id == kid) {
                        counted.push(*row);
                    }
                    stack.push((*kid, depth + 1, min_start.max(kid_start.lower())));
                }
            }
        }
    }
    counted
}

/// Fixture identity: file count is part of the id (`"<count>:<hash>"`).
fn fixture_id_and_files(fixture: &Path) -> Result<(String, u64)> {
    let mut paths = Vec::new();
    collect_relative_paths(fixture, fixture, &mut paths)?;
    paths.sort();
    let mut hasher = Sha256::new();
    for p in &paths {
        hasher.update(p.as_bytes());
        hasher.update(b"\n");
    }
    let digest = hasher.finalize();
    let hex = hex::encode(digest);
    let short = hex.get(..12).unwrap_or(hex.as_str());
    let files = u64::try_from(paths.len()).unwrap_or(u64::MAX);
    Ok((format!("{}:{}", paths.len(), short), files))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FixtureProvenance {
    commits: u64,
    root_commit: Option<String>,
}

/// Commits + single root commit over the fixture's `HEAD` history; an unborn
/// fixture keeps working but records `None` (identity unavailable, so the
/// receipt cannot qualify). Any other git failure is a hard error: a corrupt
/// repository must not be recorded as "unborn".
fn fixture_provenance(fixture: &Path) -> Result<FixtureProvenance> {
    let head = Command::new("git")
        .args(["rev-parse", "--verify", "HEAD"])
        .current_dir(fixture)
        .output()
        .into_diagnostic()?;
    if !head.status.success() {
        let branch = Command::new("git")
            .args(["symbolic-ref", "--quiet", "HEAD"])
            .current_dir(fixture)
            .output()
            .into_diagnostic()?;
        if !branch.status.success() {
            return Err(miette!(
                "fixture git HEAD neither names a branch nor resolves to a commit: {}",
                fixture.display()
            ));
        }
        let branch_ref = String::from_utf8_lossy(&branch.stdout).trim().to_string();
        let resolved = Command::new("git")
            .args(["rev-parse", "--verify", "--quiet", branch_ref.as_str()])
            .current_dir(fixture)
            .output()
            .into_diagnostic()?;
        let stderr = String::from_utf8_lossy(&resolved.stderr).trim().to_string();
        if resolved.status.success() {
            return Err(miette!(
                "fixture git HEAD does not resolve to a commit although {branch_ref} exists: {}",
                fixture.display()
            ));
        }
        if !stderr.is_empty() {
            // `--quiet` prints nothing for a genuinely unborn branch, so any
            // diagnostic here means a broken ref or a corrupt object store.
            return Err(miette!(
                "fixture git HEAD could not be resolved ({stderr}): {}",
                fixture.display()
            ));
        }
        // An unborn branch has no commit object yet; that is the only case that
        // records zero commits instead of failing.
        return Ok(FixtureProvenance {
            commits: 0,
            root_commit: None,
        });
    }
    let commits_text = git_stdout(fixture, &["rev-list", "--count", "HEAD"])?;
    let commits: u64 = commits_text
        .trim()
        .parse()
        .map_err(|e| miette!("fixture commit count is not a number ({e})"))?;
    let roots_text = git_stdout(fixture, &["rev-list", "--max-parents=0", "HEAD"])?;
    let roots = roots_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    let root_commit = if roots.len() == 1 {
        Some(roots[0].to_string())
    } else {
        None
    };
    Ok(FixtureProvenance {
        commits,
        root_commit,
    })
}

fn git_stdout(fixture: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(fixture)
        .output()
        .into_diagnostic()?;
    if !output.status.success() {
        return Err(miette!(
            "git {} failed in {}: {}",
            args.join(" "),
            fixture.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn execute_check(args: &BenchCliArgs) -> Result<()> {
    let embed = env!("LEDGERFUL_GIT_SHA");
    if embed == "unknown" {
        return Err(miette!(
            "build sha unknown; no perfBudgetCheck verdict can be issued"
        ));
    }
    let mut receipts = Vec::with_capacity(args.check.len());
    for path in &args.check {
        let text = fs::read_to_string(path).into_diagnostic()?;
        let mut stored: StoredBench = serde_json::from_str(&text)
            .map_err(|e| miette!("failed to parse {}: {e}", path.display()))?;
        if stored.kind != KIND_WORKLOAD_BENCH {
            return Err(miette!(
                "{} is not a workloadBench receipt (kind: {})",
                path.display(),
                stored.kind
            ));
        }
        if stored.schema_version != SCHEMA_VERSION {
            return Err(miette!(
                "{} has unsupported schemaVersion {} (expected {SCHEMA_VERSION})",
                path.display(),
                stored.schema_version
            ));
        }
        stored.receipt_path = path.display().to_string();
        receipts.push(stored);
    }

    let packet = perf_budget::check(&receipts, embed);
    let json = serde_json::to_string_pretty(&packet).into_diagnostic()?;
    if args.json {
        println!("{json}");
    } else {
        print_human_check(&packet);
    }
    if packet.status == perf_budget::STATUS_WITHIN_BUDGET {
        return Ok(());
    }
    for result in &packet.results {
        if result.status != perf_budget::STATUS_WITHIN_BUDGET {
            eprintln!(
                "{:>22}  {}  {}",
                result.status,
                result.workload,
                result.reason.clone().unwrap_or_default()
            );
        }
    }
    Err(miette!(
        "perf budget check failed: {} over budget, {} unqualified",
        packet.violations,
        packet.unqualified
    ))
}

fn print_human_check(packet: &perf_budget::PerfBudgetCheck) {
    println!("kind            {}", packet.kind);
    println!("status          {}", packet.status);
    println!("violations      {}", packet.violations);
    println!("unqualified     {}", packet.unqualified);
    for result in &packet.results {
        println!(
            "result          {} {} p50={} p95={} target={} status={}",
            result.workload,
            result.host_class,
            result.p50_ms,
            result.p95_ms,
            result.target_status,
            result.status
        );
    }
}

fn execute_compare(args: &BenchCliArgs) -> Result<()> {
    if args.compare.len() != 2 {
        return Err(miette!("--compare requires exactly two JSON paths"));
    }
    let a_path = &args.compare[0];
    let b_path = &args.compare[1];
    let a = read_bench_file(a_path)?;
    let b = read_bench_file(b_path)?;
    if let Some(reason) = compare_mismatch_reason(&a, &b) {
        return Err(miette!(
            "bench --compare refused ({reason}); no workloadBenchCompare JSON written"
        ));
    }
    let envelope = WorkloadBenchCompare {
        schema_version: SCHEMA_VERSION,
        kind: KIND_COMPARE,
        a_path: a_path.display().to_string(),
        b_path: b_path.display().to_string(),
        a_build_sha: a.build_sha.clone(),
        b_build_sha: b.build_sha.clone(),
        delta_p50_ms: b.p50_ms - a.p50_ms,
        delta_p95_ms: b.p95_ms - a.p95_ms,
        comparable: true,
    };
    let json = serde_json::to_string_pretty(&envelope).into_diagnostic()?;
    if args.json {
        println!("{json}");
    } else {
        println!("kind            {KIND_COMPARE}");
        println!("aPath           {}", envelope.a_path);
        println!("bPath           {}", envelope.b_path);
        println!("aBuildSha       {}", envelope.a_build_sha);
        println!("bBuildSha       {}", envelope.b_build_sha);
        println!("aP50Ms          {}", a.p50_ms);
        println!("aP95Ms          {}", a.p95_ms);
        println!("bP50Ms          {}", b.p50_ms);
        println!("bP95Ms          {}", b.p95_ms);
        println!("deltaP50Ms      {}", envelope.delta_p50_ms);
        println!("deltaP95Ms      {}", envelope.delta_p95_ms);
        println!("comparable      {}", envelope.comparable);
    }
    Ok(())
}

/// Embed must equal engine HEAD and must not be the build.rs fail-soft token.
pub(crate) fn sha_matches(embed: &str, git_head: &str) -> bool {
    embed != "unknown" && embed == git_head
}

fn git_short_head(engine_root: &Path) -> Result<String> {
    let output = Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .current_dir(engine_root)
        .output()
        .into_diagnostic()?;
    if !output.status.success() {
        return Err(miette!(
            "git rev-parse --short=12 HEAD failed in {}: {}",
            engine_root.display(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn prepare_cold_fixture(fixture_canon: &Path, engine_canon: &Path) -> Result<()> {
    if fixture_canon == engine_canon {
        return Err(miette!("refusing to wipe engine .ledgerful"));
    }
    if !fixture_canon.join(".git").exists() {
        return Err(miette!(
            "refusing wipe: fixture is not a git repository: {}",
            fixture_canon.display()
        ));
    }
    let state = fixture_canon.join(".ledgerful");
    if state.exists() {
        fs::remove_dir_all(&state).into_diagnostic()?;
    }
    // Empty dirs only — sqlite cannot create `ledger.db` without `state/`.
    // Do not migrate: a legacy sibling stays on disk so the next sample is cold.
    let root = Utf8Path::from_path(fixture_canon)
        .ok_or_else(|| miette!("fixture path is not UTF-8: {}", fixture_canon.display()))?;
    Layout::new(root).ensure_state_tree()?;
    Ok(())
}

#[cfg(test)]
fn fixture_id_for(fixture: &Path) -> Result<String> {
    fixture_id_and_files(fixture).map(|(id, _)| id)
}

fn is_fixture_leaf(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() || meta.is_file() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn target_parent_is_build_root(root: &Path, dir: &Path) -> bool {
    dir.join("Cargo.toml").is_file()
        || dir.join("pom.xml").is_file()
        || dir.join("build.sbt").is_file()
        || sbt_meta_project_dir(root, dir)
}

fn sbt_meta_project_dir(root: &Path, dir: &Path) -> bool {
    let mut cursor = dir;
    loop {
        // Stop before `parent()` so a fixture root named `project` does
        // not consult a `build.sbt` outside the fixture.
        if cursor == root {
            return false;
        }
        match cursor.file_name() {
            Some(name) if name == "project" => {}
            _ => return false,
        }
        let Some(parent) = cursor.parent() else {
            return false;
        };
        if parent.join("build.sbt").is_file() {
            return true;
        }
        cursor = parent;
    }
}

fn collect_relative_paths(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .into_diagnostic()?
        .collect::<io::Result<Vec<_>>>()
        .into_diagnostic()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        if name == ".git" || name == ".ledgerful" {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| miette!("fixture scan failed for {}: {e}", path.display()))?;
        // Do not follow directory symlinks / reparse points (cycles or
        // paths outside the fixture). Record the link itself as a leaf,
        // including a link named `target` or `node_modules`.
        if is_fixture_leaf(&meta) {
            let rel = path.strip_prefix(root).into_diagnostic()?;
            out.push(rel.to_string_lossy().replace('\\', "/"));
            continue;
        }
        if meta.is_dir() {
            if name == "node_modules" {
                continue;
            }
            // Skip a build `target/` when this directory has `Cargo.toml`,
            // `pom.xml`, or `build.sbt`, or when it is an sbt `project`
            // chain whose parent has `build.sbt`. That chain walk stops
            // at the fixture root. `src/target/` stays source.
            if name == "target" && target_parent_is_build_root(root, dir) {
                continue;
            }
            collect_relative_paths(root, &path, out)?;
        }
    }
    Ok(())
}

/// True for a Windows path that is rooted in a drive but not absolute
/// (`C:out.json`). `Path::join` silently drops the engine root for these, so the
/// resolved path would depend on the process CWD.
fn reject_drive_relative(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::Component;
        let mut components = path.components();
        if let Some(Component::Prefix(_)) = components.next() {
            return !matches!(components.next(), Some(Component::RootDir));
        }
        false
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Compare two output paths after cleaning `..`/`.` segments. Windows paths are
/// case-insensitive, so they are compared case-folded.
fn same_path(a: &Path, b: &Path) -> bool {
    use path_clean::PathClean;
    let (a, b) = (a.clean(), b.clean());
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

fn resolve_output_path(
    requested: Option<&Path>,
    engine_root: &Path,
    build_sha: &str,
    workload: &str,
) -> PathBuf {
    match requested {
        Some(p) if p.is_absolute() => p.to_path_buf(),
        Some(p) => engine_root.join(p),
        None => engine_root
            .join("output")
            .join("bench")
            .join(format!("{build_sha}-{workload}.json")),
    }
}

pub(crate) fn os_name() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

fn print_human_run(report: &WorkloadBenchReport<'_>, output_path: &Path) {
    println!("kind            {}", report.kind);
    println!("workload        {}", report.workload);
    println!("buildSha        {}", report.build_sha);
    println!("gitHead         {}", report.git_head);
    println!("n               {}", report.n);
    println!("p50Ms           {}", report.p50_ms);
    println!("p95Ms           {}", report.p95_ms);
    println!("startState      {}", report.start_state);
    println!("fixtureId       {}", report.fixture_id);
    println!("fixtureFiles    {}", report.fixture_files);
    println!("fixtureCommits  {}", report.fixture_commits);
    println!(
        "fixtureRoot     {}",
        report.fixture_root_commit.unwrap_or("null")
    );
    println!("hostClass       {}", report.host_class);
    println!("childArgs       {}", report.child_args.join(" "));
    println!(
        "setupMs         {}",
        report
            .setup_ms
            .map_or_else(|| "null".to_string(), |v| v.to_string())
    );
    println!(
        "warmupMs        {}",
        report
            .warmup_ms
            .map_or_else(|| "null".to_string(), |v| v.to_string())
    );
    println!(
        "peakRssBytes    {}",
        report
            .peak_rss_bytes
            .map_or_else(|| "null".to_string(), |v| v.to_string())
    );
    println!("rssTicks        {}", report.rss_ticks);
    println!("rssMeasured     {}", report.rss_measured_samples);
    println!("samplerWallMs   {}", report.sampler_wall_ms);
    println!("os              {}", report.os);
    println!("targetTriple    {}", report.target_triple);
    println!("comparable      {}", report.comparable);
    println!(
        "samplesMs       {}",
        report
            .samples_ms
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",")
    );
    println!(
        "observedMs      {}",
        report
            .observed_ms
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",")
    );
    println!("wrote           {}", output_path.display());
}

fn read_bench_file(path: &Path) -> Result<StoredBench> {
    let text = fs::read_to_string(path).into_diagnostic()?;
    serde_json::from_str(&text).map_err(|e| miette!("failed to parse {}: {e}", path.display()))
}

pub(crate) fn compare_mismatch_reason(a: &StoredBench, b: &StoredBench) -> Option<&'static str> {
    if a.kind != KIND_WORKLOAD_BENCH || b.kind != KIND_WORKLOAD_BENCH {
        return Some("kind");
    }
    if a.schema_version != SCHEMA_VERSION || b.schema_version != SCHEMA_VERSION {
        return Some("schemaVersion");
    }
    if a.workload != b.workload {
        return Some("workload");
    }
    if a.fixture_id != b.fixture_id {
        return Some("fixtureId");
    }
    if a.os != b.os {
        return Some("os");
    }
    if a.target_triple != b.target_triple {
        return Some("targetTriple");
    }
    None
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkloadBenchReport<'a> {
    schema_version: u32,
    kind: &'a str,
    workload: &'a str,
    build_sha: &'a str,
    git_head: &'a str,
    n: usize,
    samples_ms: &'a [i64],
    observed_ms: &'a [i64],
    p50_ms: i64,
    p95_ms: i64,
    start_state: &'a str,
    fixture_id: &'a str,
    fixture_files: u64,
    fixture_commits: u64,
    fixture_root_commit: Option<&'a str>,
    child_args: &'a [&'a str],
    host_class: &'a str,
    peak_rss_bytes: Option<u64>,
    rss_ticks: u64,
    rss_measured_samples: u64,
    sampler_wall_ms: u64,
    setup_ms: Option<i64>,
    warmup_ms: Option<i64>,
    os: &'a str,
    target_triple: &'a str,
    comparable: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkloadBenchCompare {
    schema_version: u32,
    kind: &'static str,
    a_path: String,
    b_path: String,
    a_build_sha: String,
    b_build_sha: String,
    delta_p50_ms: i64,
    delta_p95_ms: i64,
    comparable: bool,
}

/// Parsed `workloadBench` receipt. The nine original fields stay required (an
/// older receipt missing `os`/`targetTriple` must fail to parse); the fifteen
/// additive fields are field-level `#[serde(default)]` so pre-0564 receipts
/// still parse and then report `invalid-receipt` / `insufficient-samples`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredBench {
    pub(crate) schema_version: u32,
    pub(crate) kind: String,
    pub(crate) workload: String,
    pub(crate) build_sha: String,
    pub(crate) p50_ms: i64,
    pub(crate) p95_ms: i64,
    pub(crate) fixture_id: String,
    pub(crate) os: String,
    pub(crate) target_triple: String,
    #[serde(default)]
    pub(crate) n: usize,
    #[serde(default)]
    pub(crate) samples_ms: Vec<i64>,
    #[serde(default)]
    pub(crate) observed_ms: Vec<i64>,
    #[serde(default)]
    #[allow(dead_code)] // recorded on every receipt for the measurement/docs leg
    pub(crate) sampler_wall_ms: u64,
    #[serde(default)]
    pub(crate) fixture_root_commit: Option<String>,
    #[serde(default)]
    pub(crate) child_args: Vec<String>,
    #[serde(default)]
    pub(crate) start_state: String,
    #[serde(default)]
    pub(crate) setup_ms: Option<i64>,
    #[serde(default)]
    pub(crate) warmup_ms: Option<i64>,
    #[serde(default)]
    pub(crate) host_class: String,
    #[serde(default)]
    pub(crate) fixture_files: u64,
    #[serde(default)]
    pub(crate) fixture_commits: u64,
    #[serde(default)]
    pub(crate) peak_rss_bytes: Option<u64>,
    #[serde(default)]
    pub(crate) rss_ticks: u64,
    #[serde(default)]
    pub(crate) rss_measured_samples: u64,
    #[serde(skip)]
    pub(crate) receipt_path: String,
}

#[cfg(test)]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
mod tests {
    use super::*;
    use crate::cli::args::{BenchWorkload, DEFAULT_BENCH_RUNS};

    /// Start-time lookup for tests that supply an explicit map.
    fn from_map(starts: &BTreeMap<u32, u64>) -> impl Fn(u32) -> StartTime + '_ {
        move |pid| match starts.get(&pid).copied().unwrap_or(0) {
            0 => StartTime::Unknown,
            secs => StartTime::CoarseSec(secs),
        }
    }

    #[test]
    fn sha_matches_equal_12hex_true() {
        assert!(sha_matches("7ee31ed22b15", "7ee31ed22b15"));
    }

    #[test]
    fn sha_matches_unknown_embed_false() {
        assert!(!sha_matches("unknown", "unknown"));
        assert!(!sha_matches("unknown", "7ee31ed22b15"));
    }

    #[test]
    fn sha_matches_mismatch_false() {
        assert!(!sha_matches("aaaaaaaaaaaa", "bbbbbbbbbbbb"));
    }

    #[test]
    fn percentile_sorted_n5_matches_timings_rank() {
        let sorted = [10_i64, 20, 30, 40, 50];
        assert_eq!(percentile_sorted(&sorted, 50), 30);
        assert_eq!(percentile_sorted(&sorted, 95), 50);
    }

    #[test]
    fn compare_mismatch_reason_kind_or_fixture() {
        let a = StoredBench {
            schema_version: 1,
            kind: KIND_WORKLOAD_BENCH.to_string(),
            workload: "index-cold".into(),
            build_sha: "aaa".into(),
            p50_ms: 10,
            p95_ms: 20,
            fixture_id: "1:abc".into(),
            os: "windows".into(),
            target_triple: "x86_64-pc-windows-msvc".into(),
            ..Default::default()
        };
        let mut b = a.clone();
        b.build_sha = "bbb".into();
        b.p50_ms = 15;
        b.p95_ms = 25;
        assert_eq!(compare_mismatch_reason(&a, &b), None);
        assert_eq!(b.p95_ms - a.p95_ms, 5);
        assert_eq!(b.p50_ms - a.p50_ms, 5);
        b.workload = "other".into();
        assert_eq!(compare_mismatch_reason(&a, &b), Some("workload"));
        b.workload = a.workload.clone();
        b.fixture_id = "2:zzz".into();
        assert_eq!(compare_mismatch_reason(&a, &b), Some("fixtureId"));
        b.fixture_id = a.fixture_id.clone();
        b.kind = "timings".into();
        assert_eq!(compare_mismatch_reason(&a, &b), Some("kind"));
        b.kind = KIND_WORKLOAD_BENCH.to_string();
        b.schema_version = 2;
        assert_eq!(compare_mismatch_reason(&a, &b), Some("schemaVersion"));
        b.schema_version = a.schema_version;
        b.os = "linux".into();
        assert_eq!(compare_mismatch_reason(&a, &b), Some("os"));
        b.os = a.os.clone();
        b.target_triple = "aarch64-unknown-linux-gnu".into();
        assert_eq!(compare_mismatch_reason(&a, &b), Some("targetTriple"));
        b.target_triple = a.target_triple.clone();
        assert_eq!(compare_mismatch_reason(&a, &b), None);
    }

    #[test]
    fn default_runs_is_named_five() {
        assert_eq!(DEFAULT_BENCH_RUNS, 5);
    }

    #[test]
    fn default_output_path_is_under_engine_output_bench() {
        let engine = Path::new("C:/repo");
        let p = resolve_output_path(None, engine, "abc123def456", "index-cold");
        assert_eq!(
            p,
            engine
                .join("output")
                .join("bench")
                .join("abc123def456-index-cold.json")
        );
    }

    #[test]
    fn fixture_id_propagates_scan_failure() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let file = tmp.path().join("not-a-dir.txt");
        fs::write(&file, "x").expect("write");
        let err = collect_relative_paths(&file, &file, &mut Vec::new());
        assert!(
            err.is_err(),
            "scanning a file as a directory must fail, got {err:?}"
        );
    }

    #[test]
    fn prepare_cold_fixture_keeps_legacy_marker_and_empty_tree() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let fixture = tmp.path().join("fixture");
        let engine = tmp.path().join("engine");
        fs::create_dir_all(fixture.join(".git")).expect("git dir");
        fs::create_dir_all(&engine).expect("engine dir");
        fs::create_dir_all(fixture.join(".ledgerful")).expect("old state");
        fs::write(fixture.join(".ledgerful").join("warm.txt"), "rows").expect("warm file");
        let legacy = fixture.join(crate::state::layout::LEGACY_STATE_DIR);
        fs::create_dir_all(&legacy).expect("legacy dir");
        fs::write(legacy.join("marker.txt"), "keep").expect("marker");

        prepare_cold_fixture(&fixture, &engine).expect("prepare");

        assert!(
            legacy.join("marker.txt").is_file(),
            "legacy marker must stay in the sibling directory"
        );
        assert!(
            !fixture.join(".ledgerful").join("marker.txt").exists(),
            "legacy marker must not be renamed into .ledgerful"
        );
        assert!(
            !fixture.join(".ledgerful").join("warm.txt").exists(),
            "the wiped .ledgerful file must be gone"
        );
        for child in ["logs", "tmp", "reports", "state", "search_index", "docs"] {
            assert!(
                fixture.join(".ledgerful").join(child).is_dir(),
                ".ledgerful/{child} must exist after cold prep"
            );
        }
        let root = Utf8Path::from_path(&fixture).expect("fixture utf-8");
        Layout::new(root)
            .ensure_state_dir()
            .expect("ensure_state_dir");
        assert!(
            legacy.join("marker.txt").is_file(),
            "a later ensure_state_dir must not rename the legacy directory"
        );
        assert!(!fixture.join(".ledgerful").join("marker.txt").exists());
    }

    fn write_rel(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent");
        }
        fs::write(&path, body).expect(rel);
    }

    fn assert_fixture_id_count_hex(id: &str, count: usize) {
        let (count_text, hex) = id.split_once(':').expect("id splits once on colon");
        assert_eq!(count_text, count.to_string(), "count prefix of {id}");
        assert_eq!(hex.len(), 12, "hex length of {id}");
        assert!(
            hex.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "hex must be ASCII hex, got {hex}"
        );
    }

    #[test]
    fn fixture_walk_keeps_source_target_and_target_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        write_rel(root, "Cargo.toml", "");
        write_rel(root, "src/lib.rs", "fn x() {}\n");
        write_rel(root, "src/target/mod.rs", "fn source() {}\n");
        write_rel(root, "crates/bar/Cargo.toml", "");
        write_rel(root, "crates/bar/target", "not a build tree\n");
        write_rel(root, "crates/foo/Cargo.toml", "");
        write_rel(root, "crates/foo/src/lib.rs", "fn y() {}\n");
        write_rel(root, "crates/foo/src/target/mod.rs", "fn nested() {}\n");
        write_rel(root, "extra/target", "file\n");
        write_rel(root, "extra/node_modules", "file\n");
        write_rel(root, "target/debug/foo", "bin");
        write_rel(root, "crates/foo/target/debug/foo", "bin");
        write_rel(root, "pkg/node_modules/a.js", "js");
        write_rel(root, ".git/HEAD", "ref: refs/heads/main\n");
        write_rel(root, ".ledgerful/state.db", "db");

        let mut paths = Vec::new();
        collect_relative_paths(root, root, &mut paths).expect("collect");
        paths.sort();
        assert_eq!(
            paths,
            vec![
                "Cargo.toml".to_string(),
                "crates/bar/Cargo.toml".to_string(),
                "crates/bar/target".to_string(),
                "crates/foo/Cargo.toml".to_string(),
                "crates/foo/src/lib.rs".to_string(),
                "crates/foo/src/target/mod.rs".to_string(),
                "extra/node_modules".to_string(),
                "extra/target".to_string(),
                "src/lib.rs".to_string(),
                "src/target/mod.rs".to_string(),
            ]
        );
    }

    #[test]
    fn fixture_id_changes_when_source_target_path_appears() {
        let first = tempfile::tempdir().expect("tempdir");
        let second = tempfile::tempdir().expect("tempdir");
        write_rel(first.path(), "Cargo.toml", "");
        write_rel(first.path(), "src/lib.rs", "fn x() {}\n");
        write_rel(first.path(), "target/debug/foo", "bin");
        write_rel(second.path(), "Cargo.toml", "");
        write_rel(second.path(), "src/lib.rs", "fn x() {}\n");
        write_rel(second.path(), "target/debug/foo", "bin");
        write_rel(second.path(), "src/target/mod.rs", "fn source() {}\n");

        let mut first_paths = Vec::new();
        collect_relative_paths(first.path(), first.path(), &mut first_paths).expect("collect");
        first_paths.sort();
        let mut second_paths = Vec::new();
        collect_relative_paths(second.path(), second.path(), &mut second_paths).expect("collect");
        second_paths.sort();
        assert_eq!(
            first_paths,
            vec!["Cargo.toml".to_string(), "src/lib.rs".to_string()]
        );
        assert_eq!(
            second_paths,
            vec![
                "Cargo.toml".to_string(),
                "src/lib.rs".to_string(),
                "src/target/mod.rs".to_string(),
            ]
        );

        let first_id = fixture_id_for(first.path()).expect("first id");
        let second_id = fixture_id_for(second.path()).expect("second id");
        assert_ne!(first_id, second_id);
        assert_fixture_id_count_hex(&first_id, 2);
        assert_fixture_id_count_hex(&second_id, 3);
    }

    #[test]
    fn collect_relative_paths_skips_build_trees_and_state_dirs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        fs::write(root.join("Cargo.toml"), "").expect("manifest");
        fs::create_dir_all(root.join("src")).expect("src");
        fs::write(root.join("src").join("lib.rs"), "fn x() {}\n").expect("lib");
        fs::create_dir_all(root.join(".git")).expect("git");
        fs::write(root.join(".git").join("HEAD"), "ref: refs/heads/main\n").expect("head");
        fs::create_dir_all(root.join(".ledgerful")).expect("state");
        fs::write(root.join(".ledgerful").join("state.db"), "db").expect("db");
        fs::create_dir_all(root.join("target").join("debug")).expect("target");
        fs::write(root.join("target").join("debug").join("foo"), "bin").expect("foo");
        fs::create_dir_all(root.join("pkg").join("node_modules")).expect("nm");
        fs::write(root.join("pkg").join("node_modules").join("a.js"), "js").expect("js");

        let mut paths = Vec::new();
        collect_relative_paths(root, root, &mut paths).expect("collect");
        paths.sort();
        assert_eq!(
            paths,
            vec!["Cargo.toml".to_string(), "src/lib.rs".to_string()]
        );
    }

    #[test]
    #[allow(non_snake_case)] // project test naming: feature__condition__expected
    fn collect_relative_paths__maven_and_sbt_targets__skips_build_trees_and_keeps_source() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        write_rel(root, "pom.xml", "<project/>");
        write_rel(root, "src/main/java/App.java", "class App {}");
        write_rel(root, "src/target/mod.rs", "fn source() {}");
        write_rel(root, "target/classes/App.class", "class");
        write_rel(root, "module/pom.xml", "<project/>");
        write_rel(root, "module/src/main/java/A.java", "class A {}");
        write_rel(root, "module/target/classes/A.class", "class");
        write_rel(root, "build.sbt", "");
        write_rel(root, "project/build.properties", "sbt.version=1.10.0");
        write_rel(root, "project/plugins.sbt", "");
        write_rel(root, "project/target/streams/out", "out");
        write_rel(root, "project/project/Plugins.scala", "object Plugins");
        write_rel(root, "project/project/target/cache/x", "x");
        write_rel(root, "sub/build.sbt", "");
        write_rel(root, "sub/src/main/scala/B.scala", "object B");
        write_rel(root, "sub/target/scala/classes/B.class", "class");
        write_rel(root, "plain/readme.txt", "plain");
        write_rel(root, "plain/target/keep.txt", "keep");
        write_rel(root, "notes/project/target/keep.txt", "keep");
        write_rel(root, "cased/Project/target/keep.txt", "keep");
        write_rel(root, "mavenfile/pom.xml", "<project/>");
        write_rel(root, "mavenfile/target", "file");
        write_rel(root, "extra/target", "file");
        write_rel(root, "core/src/main/scala/C.scala", "object C");
        write_rel(root, "core/target/classes/C.class", "class");

        let mut paths = Vec::new();
        collect_relative_paths(root, root, &mut paths).expect("collect");
        paths.sort();
        assert_eq!(
            paths,
            vec![
                "build.sbt".to_string(),
                "cased/Project/target/keep.txt".to_string(),
                "core/src/main/scala/C.scala".to_string(),
                "core/target/classes/C.class".to_string(),
                "extra/target".to_string(),
                "mavenfile/pom.xml".to_string(),
                "mavenfile/target".to_string(),
                "module/pom.xml".to_string(),
                "module/src/main/java/A.java".to_string(),
                "notes/project/target/keep.txt".to_string(),
                "plain/readme.txt".to_string(),
                "plain/target/keep.txt".to_string(),
                "pom.xml".to_string(),
                "project/build.properties".to_string(),
                "project/plugins.sbt".to_string(),
                "project/project/Plugins.scala".to_string(),
                "src/main/java/App.java".to_string(),
                "src/target/mod.rs".to_string(),
                "sub/build.sbt".to_string(),
                "sub/src/main/scala/B.scala".to_string(),
            ]
        );
    }

    #[test]
    #[allow(non_snake_case)] // project test naming: feature__condition__expected
    fn fixture_id_for__maven_target_and_bytes__id_follows_paths_only() {
        let clean = tempfile::tempdir().expect("tempdir");
        let built = tempfile::tempdir().expect("tempdir");
        let edited = tempfile::tempdir().expect("tempdir");
        let source_target = tempfile::tempdir().expect("tempdir");

        write_rel(clean.path(), "pom.xml", "<project/>");
        write_rel(clean.path(), "src/main/java/App.java", "class App {}");

        write_rel(built.path(), "pom.xml", "<project/>");
        write_rel(built.path(), "src/main/java/App.java", "class App {}");
        write_rel(built.path(), "target/classes/App.class", "class");

        write_rel(edited.path(), "pom.xml", "<project/>");
        write_rel(
            edited.path(),
            "src/main/java/App.java",
            "class App { int x; }",
        );

        write_rel(source_target.path(), "pom.xml", "<project/>");
        write_rel(
            source_target.path(),
            "src/main/java/App.java",
            "class App {}",
        );
        write_rel(source_target.path(), "src/target/mod.rs", "fn source() {}");

        let mut clean_paths = Vec::new();
        collect_relative_paths(clean.path(), clean.path(), &mut clean_paths).expect("collect");
        clean_paths.sort();
        let mut built_paths = Vec::new();
        collect_relative_paths(built.path(), built.path(), &mut built_paths).expect("collect");
        built_paths.sort();
        let mut edited_paths = Vec::new();
        collect_relative_paths(edited.path(), edited.path(), &mut edited_paths).expect("collect");
        edited_paths.sort();
        let mut source_paths = Vec::new();
        collect_relative_paths(
            source_target.path(),
            source_target.path(),
            &mut source_paths,
        )
        .expect("collect");
        source_paths.sort();

        let two = vec!["pom.xml".to_string(), "src/main/java/App.java".to_string()];
        assert_eq!(clean_paths, two);
        assert_eq!(built_paths, two);
        assert_eq!(edited_paths, two);
        assert_eq!(
            source_paths,
            vec![
                "pom.xml".to_string(),
                "src/main/java/App.java".to_string(),
                "src/target/mod.rs".to_string(),
            ]
        );

        let clean_id = fixture_id_for(clean.path()).expect("clean id");
        let built_id = fixture_id_for(built.path()).expect("built id");
        let edited_id = fixture_id_for(edited.path()).expect("edited id");
        let source_id = fixture_id_for(source_target.path()).expect("source id");
        assert_eq!(clean_id, built_id);
        assert_eq!(clean_id, edited_id);
        assert_ne!(clean_id, source_id);
        assert_fixture_id_count_hex(&clean_id, 2);
        assert_fixture_id_count_hex(&built_id, 2);
        assert_fixture_id_count_hex(&edited_id, 2);
        assert_fixture_id_count_hex(&source_id, 3);
    }

    #[test]
    #[allow(non_snake_case)] // project test naming: feature__condition__expected
    fn fixture_id_for__sbt_project_target__unbuilt_equals_built() {
        let unbuilt = tempfile::tempdir().expect("tempdir");
        let built = tempfile::tempdir().expect("tempdir");

        write_rel(unbuilt.path(), "build.sbt", "");
        write_rel(unbuilt.path(), "project/plugins.sbt", "");
        write_rel(unbuilt.path(), "src/main/scala/A.scala", "object A");

        write_rel(built.path(), "build.sbt", "");
        write_rel(built.path(), "project/plugins.sbt", "");
        write_rel(built.path(), "src/main/scala/A.scala", "object A");
        write_rel(built.path(), "target/scala/classes/A.class", "class");
        write_rel(built.path(), "project/target/streams/out", "out");

        let mut unbuilt_paths = Vec::new();
        collect_relative_paths(unbuilt.path(), unbuilt.path(), &mut unbuilt_paths)
            .expect("collect");
        unbuilt_paths.sort();
        let mut built_paths = Vec::new();
        collect_relative_paths(built.path(), built.path(), &mut built_paths).expect("collect");
        built_paths.sort();

        let three = vec![
            "build.sbt".to_string(),
            "project/plugins.sbt".to_string(),
            "src/main/scala/A.scala".to_string(),
        ];
        assert_eq!(unbuilt_paths, three);
        assert_eq!(built_paths, three);

        let unbuilt_id = fixture_id_for(unbuilt.path()).expect("unbuilt id");
        let built_id = fixture_id_for(built.path()).expect("built id");
        assert_eq!(unbuilt_id, built_id);
        assert_fixture_id_count_hex(&unbuilt_id, 3);
        assert_fixture_id_count_hex(&built_id, 3);
    }

    #[test]
    #[allow(non_snake_case)] // project test naming: feature__condition__expected
    fn collect_relative_paths__root_named_project_and_outside_build_sbt__records_target() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let outside = tmp.path();
        write_rel(outside, "build.sbt", "");
        let root = outside.join("project");
        write_rel(&root, "target/keep.txt", "keep");
        write_rel(&root, "src/App.scala", "object App");

        let mut paths = Vec::new();
        collect_relative_paths(&root, &root, &mut paths).expect("collect");
        paths.sort();
        assert_eq!(
            paths,
            vec!["src/App.scala".to_string(), "target/keep.txt".to_string(),]
        );
    }

    #[test]
    fn fixture_id_records_symlink_leaf_without_following() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        fs::write(root.join("real.txt"), "a").expect("write real");
        let outside = tempfile::tempdir().expect("outside");
        fs::write(outside.path().join("secret.txt"), "nope").expect("write secret");
        let link = root.join("link-out");
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(outside.path(), &link);
        #[cfg(not(windows))]
        let linked = std::os::unix::fs::symlink(outside.path(), &link);
        if linked.is_err() {
            return;
        }
        let id = fixture_id_for(root).expect("fixture id");
        let mut paths = Vec::new();
        collect_relative_paths(root, root, &mut paths).expect("collect");
        paths.sort();
        assert!(
            paths.iter().any(|p| p == "link-out" || p == "link-out/"),
            "symlink must be a leaf, got {paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p.contains("secret")),
            "must not follow symlink into outside tree: {paths:?}"
        );
        assert!(
            id.starts_with("2:"),
            "two leaves (real.txt + link), got {id}"
        );
    }

    #[test]
    fn workload_child_args_index() {
        assert_eq!(BenchWorkload::IndexCold.as_str(), "index-cold");
        assert_eq!(BenchWorkload::IndexCold.child_args(), &["index"]);
        assert_eq!(BenchWorkload::IndexCold.start_state(), "cold");
    }

    #[test]
    fn workload_table_matches_locked_argv_and_start_state() {
        let expected: [(&str, &[&str], &str); 8] = [
            ("index-cold", &["index"], "cold"),
            ("status-warm", &["ledger", "status", "--compact"], "warm"),
            (
                "search-warm",
                &["search", "change-context", "--limit", "3", "--json"],
                "warm",
            ),
            (
                "context-warm",
                &[
                    "change-context",
                    "--json",
                    "--paths",
                    "src/main.rs",
                    "--timeout",
                    "120",
                ],
                "warm",
            ),
            ("doctor-warm", &["doctor", "--json"], "warm"),
            (
                "hotspots-warm",
                &[
                    "hotspots",
                    "--timeout",
                    "120",
                    "explain",
                    "src/main.rs",
                    "--json",
                ],
                "warm",
            ),
            (
                "impact-warm",
                &[
                    "impact",
                    "--paths",
                    "src/main.rs",
                    "--json",
                    "--timeout",
                    "120",
                ],
                "warm",
            ),
            (
                "review-warm",
                &["review", "HEAD~5..HEAD", "--json", "--timeout", "120"],
                "warm",
            ),
        ];
        assert_eq!(BenchWorkload::ALL.len(), expected.len());
        for (workload, (slug, argv, state)) in BenchWorkload::ALL.iter().zip(expected) {
            assert_eq!(workload.as_str(), slug);
            assert_eq!(workload.child_args(), argv);
            assert_eq!(workload.start_state(), state);
            assert_eq!(workload.expects_setup(), state == "warm");
        }
        assert!(BenchWorkload::StatusWarm.expects_setup());
        assert!(!BenchWorkload::IndexCold.expects_setup());
        assert!(BenchWorkload::ImpactWarm.emits_json());
        assert!(!BenchWorkload::StatusWarm.emits_json());
    }

    #[test]
    fn partial_marker__top_level_completeness_stop__rejected() {
        let stdout = r#"{"status":"ready","completeness":{"stop":"budget"}}"#;
        let marker = partial_marker(BenchWorkload::ImpactWarm, stdout, "").expect("parse");
        assert_eq!(marker, Some("completeness.stop: budget"));
    }

    #[test]
    fn partial_marker__nested_blast_completeness_stop__rejected() {
        let stdout = r#"{"status":"ready","blast":{"completeness":{"stop":"cancelled"}}}"#;
        let marker = partial_marker(BenchWorkload::ReviewWarm, stdout, "").expect("parse");
        assert_eq!(marker, Some("completeness.stop: cancelled"));
    }

    #[test]
    fn partial_marker__nested_blast_status__not_read_as_packet_status() {
        // A nested `blast.status` is not the packet status and must never reject.
        let stdout = r#"{"status":"ready","blast":{"status":"not_ready"},"tests":{"status":"ok"}}"#;
        let marker = partial_marker(BenchWorkload::ReviewWarm, stdout, "").expect("parse");
        assert_eq!(marker, None);
    }

    #[rstest::rstest]
    #[case(r#"{"status":"not_ready"}"#, Some("status: not_ready"))]
    #[case(r#"{ "status" : "ready" }"#, None)]
    #[case(r#"{"status":"empty"}"#, None)]
    fn partial_marker__context_status__only_not_ready_rejects(
        #[case] stdout: &str,
        #[case] expected: Option<&'static str>,
    ) {
        let marker = partial_marker(BenchWorkload::ContextWarm, stdout, "").expect("parse");
        assert_eq!(marker, expected);
    }

    #[rstest::rstest]
    #[case("prospective analysis stopped: overall budget")]
    #[case("review stopped: overall budget")]
    #[case("hotspots stopped: overall budget")]
    #[case("history walk stopped (budget)")]
    #[case("history walk stopped (cancelled)")]
    #[case("history walk truncated")]
    fn partial_marker__stderr_tokens__rejected(#[case] stderr: &str) {
        let marker = partial_marker(BenchWorkload::StatusWarm, "", stderr).expect("parse");
        assert!(marker.is_some(), "stderr token must reject: {stderr}");
    }

    #[test]
    fn partial_marker__json_workload_with_plain_stdout__hard_error_rejects() {
        let err = partial_marker(BenchWorkload::DoctorWarm, "not json at all", "");
        assert!(
            err.is_err(),
            "a --json workload with unparseable stdout must fail closed"
        );
    }

    #[test]
    fn partial_marker__text_workload_ignores_stdout() {
        let marker = partial_marker(BenchWorkload::StatusWarm, "not json at all", "")
            .expect("text workload does not parse stdout");
        assert_eq!(marker, None);
    }

    #[test]
    fn sampler_interval__first_look_is_short__then_the_steady_tick() {
        // A workload that finishes inside one steady tick must still be observed:
        // the sampler starts before the child is spawned, so the first wait is
        // short. Every later wait keeps the wider tick.
        // Nothing observed yet: keep looking quickly, up to the cap.
        assert_eq!(sampler_interval(0, 0), FIRST_SAMPLER_TICK);
        assert_eq!(sampler_interval(1, 0), FIRST_SAMPLER_TICK);
        assert_eq!(sampler_interval(MAX_FIRST_LOOKS - 1, 0), FIRST_SAMPLER_TICK);
        // Cap reached, or a process already seen: steady tick.
        assert_eq!(sampler_interval(MAX_FIRST_LOOKS, 0), SAMPLER_TICK);
        assert_eq!(sampler_interval(0, 1), SAMPLER_TICK);
        assert_eq!(sampler_interval(99, 3), SAMPLER_TICK);
        assert!(
            FIRST_SAMPLER_TICK < SAMPLER_TICK,
            "the first look must be shorter than the steady tick"
        );
    }

    #[test]
    fn tree_rss__excludes_root_and_survives_cycle__sums_descendants() {
        // root 10 -> 11 -> 12; 20 is unrelated; 12 -> 10 closes a cycle.
        let rows = [
            (10_u32, None, 1_000_u64),
            (11, Some(10), 2_000),
            (12, Some(11), 4_000),
            (20, None, 8_000),
        ];
        assert_eq!(tree_rss(&rows, &|_| StartTime::Unknown, 10), 6_000);
        let cyclic = [
            (10_u32, Some(12), 1_000_u64),
            (11, Some(10), 2_000),
            (12, Some(11), 4_000),
        ];
        assert_eq!(
            tree_rss(&cyclic, &|_| StartTime::Unknown, 10),
            6_000,
            "a cycle must not double-count or hang"
        );
    }

    #[test]
    fn tree_rss__chain_deeper_than_32__stops_at_the_cap() {
        // 0 <- 1 <- ... <- 40; every node has the same working set. Depth 1 is
        // a direct child and depth 32 is still counted; depth 33+ is not walked.
        let mut rows = vec![(0_u32, None, 1_000_u64)];
        for pid in 1..=40_u32 {
            rows.push((pid, Some(pid - 1), 1_000));
        }
        assert_eq!(
            tree_rss(&rows, &|_| StartTime::Unknown, 0),
            32_000,
            "only depths 1..=32 contribute; the walk must terminate at the cap"
        );
    }

    #[test]
    fn walk_descendants__matches_tree_rss__and_excludes_root_and_unrelated() {
        // root 10 -> 11 -> 12; 20 is unrelated.
        let rows = [
            (10_u32, None, 1_000_u64),
            (11, Some(10), 2_000),
            (12, Some(11), 4_000),
            (20, None, 8_000),
        ];
        let walked = walk_descendants(&rows, &|_| StartTime::Unknown, 10);
        assert_eq!(walked.len(), 2, "the root and unrelated 20 are excluded");
        let summed = walked
            .iter()
            .fold(0_u64, |total, (_, _, memory)| total.saturating_add(*memory));
        assert_eq!(
            summed,
            tree_rss(&rows, &|_| StartTime::Unknown, 10),
            "the trace and the metric must count the same rows"
        );
    }

    #[test]
    fn walk_descendants__newer_intermediate__tightens_the_bound_for_its_children() {
        // root S.4 -> 11 CoarseSec(S+1) -> 12 Precise(S.5). 12 started before its
        // own parent, so it must be rejected; losing the `max` would keep the
        // root's bound and admit it.
        let s: u64 = 100;
        let rows = [
            (10_u32, None, 1_000_u64),
            (11, Some(10), 2_000),
            (12, Some(11), 3_000),
        ];
        let start_of = |pid: u32| match pid {
            10 => StartTime::Precise(s * 10_000_000 + 4_000_000),
            11 => StartTime::CoarseSec(s + 1),
            12 => StartTime::Precise(s * 10_000_000 + 5_000_000),
            _ => StartTime::Unknown,
        };

        let pids = walk_descendants(&rows, &start_of, 10)
            .iter()
            .map(|(pid, _, _)| *pid)
            .collect::<Vec<_>>();
        assert_eq!(
            pids,
            vec![11_u32],
            "the newer intermediate must tighten the bound for its children"
        );
    }

    #[test]
    fn walk_descendants__mixed_precision__keeps_the_tightest_ancestor_bound() {
        // root S.4 -> 11 CoarseSec(S) -> 12 Precise(S.6) must count, 13 Precise(S.2)
        // must not: the coarse node must neither relax nor inflate the bound.
        let s: u64 = 100;
        let rows = [
            (10_u32, None, 1_000_u64),
            (11, Some(10), 2_000),
            (12, Some(11), 3_000),
            (13, Some(11), 4_000),
        ];
        let start_of = |pid: u32| match pid {
            10 => StartTime::Precise(s * 10_000_000 + 4_000_000),
            11 => StartTime::CoarseSec(s),
            12 => StartTime::Precise(s * 10_000_000 + 6_000_000),
            13 => StartTime::Precise(s * 10_000_000 + 2_000_000),
            _ => StartTime::Unknown,
        };

        let pids = walk_descendants(&rows, &start_of, 10)
            .iter()
            .map(|(pid, _, _)| *pid)
            .collect::<Vec<_>>();
        assert!(pids.contains(&11), "the coarse child counts: {pids:?}");
        assert!(
            pids.contains(&12),
            "a precise child after the coarse node must count: {pids:?}"
        );
        assert!(
            !pids.contains(&13),
            "a child older than the root bound must be rejected: {pids:?}"
        );
    }

    #[test]
    fn walk_descendants__coarse_root__accepts_a_later_precise_child() {
        let s: u64 = 100;
        let rows = [(10_u32, None, 1_000_u64), (11, Some(10), 2_000)];
        let start_of = |pid: u32| match pid {
            10 => StartTime::CoarseSec(s),
            11 => StartTime::Precise(s * 10_000_000 + 5_000_000),
            _ => StartTime::Unknown,
        };
        assert_eq!(
            walk_descendants(&rows, &start_of, 10).len(),
            1,
            "a coarse root must not reject a real child that started inside its second"
        );
    }

    #[test]
    fn edge_is_possible__coarse_child__accepted_within_its_second_only() {
        // Parent started at S.4 (100 ns precise).
        let parent = StartTime::Precise(100 * 10_000_000 + 4_000_000);
        // A real child that fell back to whole-second `sysinfo` time still counts:
        // its second contains the parent's instant.
        assert!(
            edge_is_possible(parent.lower(), StartTime::CoarseSec(100)),
            "a same-second coarse child must not be dropped"
        );
        // A coarse child from an earlier second is impossible.
        assert!(
            !edge_is_possible(parent.lower(), StartTime::CoarseSec(99)),
            "a coarse child from the previous second must be rejected"
        );
        // Precise values compare exactly.
        assert!(
            !edge_is_possible(parent.lower(), StartTime::Precise(100 * 10_000_000)),
            "a precise child that predates its parent must be rejected"
        );
        assert!(edge_is_possible(
            parent.lower(),
            StartTime::Precise(100 * 10_000_000 + 5_000_000)
        ));
        // Unknown imposes no constraint in either direction.
        assert!(edge_is_possible(parent.lower(), StartTime::Unknown));
        assert!(edge_is_possible(0, StartTime::CoarseSec(1)));
    }

    #[cfg(windows)]
    #[test]
    fn precise_start_time__reports_unix_epoch_100ns_that_orders_sub_second_spawns() {
        use std::time::{SystemTime, UNIX_EPOCH};

        // The whole point: `sysinfo` reports whole seconds, so a pid recycled in
        // the same second is indistinguishable. `GetProcessTimes` is 100 ns.
        let mut first = std::process::Command::new("cmd")
            .args(["/C", "ping", "-n", "2", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn first");
        let mut second = std::process::Command::new("cmd")
            .args(["/C", "ping", "-n", "2", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn second");

        let first_start = precise_start_time(first.id());
        let second_start = precise_start_time(second.id());
        // Reap before asserting so a failure does not leak children.
        let _ = first.wait();
        let _ = second.wait();

        let first_start = first_start.expect("first start time");
        let second_start = second_start.expect("second start time");

        // Epoch: the value must be Unix 100 ns ticks, not Windows 1601 ticks.
        let now_100ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos() as u64
            / 100;
        assert!(
            first_start <= now_100ns && now_100ns - first_start < 60 * 10_000_000,
            "start time must be Unix-epoch 100 ns ticks close to now: {first_start} vs {now_100ns}"
        );

        // Resolution: a seconds-only source always lands on a whole second.
        assert!(
            !first_start.is_multiple_of(10_000_000) || !second_start.is_multiple_of(10_000_000),
            "start times must carry sub-second precision: {first_start}, {second_start}"
        );
        assert!(
            second_start > first_start,
            "100 ns creation times must order processes spawned back to back: \
             {first_start} then {second_start}"
        );
    }

    #[test]
    fn walk_descendants__recycled_parent_pid__rejects_the_false_subtree() {
        // Hosted doctor-warm shape: a bench child (11) exits, its pid is recycled
        // by a boot-time service (20) that started long before the bench. A later
        // bench child (12) started after its parent and must still count, and an
        // unknown-start intermediate (30) must not reset the ancestor bound for a
        // boot-time subtree behind it (31).
        let rows = [
            (10_u32, None, 1_000_u64),
            (11, Some(10), 22_000_000),
            (12, Some(11), 23_000_000),
            (20, Some(11), 130_000_000),
            (21, Some(20), 100_000_000),
            (30, Some(11), 0),
            (31, Some(30), 50_000_000),
            (32, Some(30), 24_000_000),
        ];
        let mut starts = BTreeMap::new();
        starts.insert(10_u32, 100_u64);
        starts.insert(11, 100);
        starts.insert(12, 105);
        starts.insert(20, 5);
        starts.insert(21, 5);
        starts.insert(30, 0);
        starts.insert(31, 5);
        starts.insert(32, 105);

        let counted = walk_descendants(&rows, &from_map(&starts), 10);
        let pids = counted.iter().map(|(pid, _, _)| *pid).collect::<Vec<_>>();
        assert!(pids.contains(&11), "the bench child must count: {pids:?}");
        assert!(
            pids.contains(&12),
            "a child spawned after its parent must count: {pids:?}"
        );
        // An unknown-start node is still a real process: keep it, and keep a real
        // child of it that started after the ancestor bound. Dropping the
        // `child_start > 0` guard would reject both and still pass the rest.
        assert!(
            pids.contains(&30),
            "an unknown-start intermediate must not be dropped: {pids:?}"
        );
        assert!(
            pids.contains(&32),
            "a real child of an unknown-start node must count: {pids:?}"
        );
        for rejected in [20_u32, 21, 31] {
            assert!(
                !pids.contains(&rejected),
                "the boot-time subtree must be rejected (pid {rejected}): {pids:?}"
            );
        }
        assert_eq!(
            tree_rss(&rows, &from_map(&starts), 10),
            69_000_000,
            "the peak must be the bench children, not the boot-time services"
        );

        // Without start times nothing is rejected: the old behaviour, kept as the
        // fallback when the platform cannot report start times.
        assert_eq!(tree_rss(&rows, &|_| StartTime::Unknown, 10), 349_000_000);
    }

    #[test]
    fn observe_tick__tracing__changes_no_measured_field() {
        // The traced and untraced paths are the same fold; a traced receipt must
        // stay comparable with an untraced one.
        let rows = [
            (10_u32, None, 1_000_u64),
            (11, Some(10), 2_000),
            (12, Some(11), 4_000),
            (20, None, 8_000),
        ];
        let name_of = |pid: u32| {
            if pid == 11 {
                "ledgerful".to_string()
            } else {
                String::new()
            }
        };

        // `observe_tick` folds the membership it is given; the walk that decides
        // membership is tested separately.
        let counted = walk_descendants(&rows, &|_| StartTime::Unknown, 10);
        let mut untraced = SamplerSample::default();
        observe_tick(
            TickObservation {
                counted: &counted,
                starts: &BTreeMap::new(),
                sample_index: 0,
                tick: 1,
            },
            &name_of,
            &|_| "ledgerful doctor".to_string(),
            &mut untraced,
            None,
        )
        .expect("untraced tick");

        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("rss-trace.jsonl");
        RssTraceWriter::create(&path, 10).expect("create trace");
        let mut writer = RssTraceWriter::open_append(&path).expect("append trace");
        let mut traced = SamplerSample::default();
        observe_tick(
            TickObservation {
                counted: &counted,
                starts: &BTreeMap::new(),
                sample_index: 0,
                tick: 1,
            },
            &name_of,
            &|_| "ledgerful doctor".to_string(),
            &mut traced,
            Some(&mut writer),
        )
        .expect("traced tick");
        writer.flush().expect("flush trace");

        assert_eq!(
            traced, untraced,
            "tracing must not change ticks, peak or sampler wall time"
        );
        assert_eq!(traced.ticks, 1);
        assert_eq!(traced.peak_bytes, Some(6_000));

        let text = fs::read_to_string(&path).expect("read trace");
        let lines = text.lines().collect::<Vec<_>>();
        assert_eq!(
            lines.len(),
            3,
            "header plus the two counted descendants; unrelated 20 is not traced"
        );
        assert!(
            lines[0].contains("\"kind\":\"rssTrace\""),
            "trace must open with its header: {}",
            lines[0]
        );
        let first: serde_json::Value = serde_json::from_str(lines[1]).expect("trace row json");
        assert_eq!(first["pid"], 11);
        assert_eq!(first["ppid"], 10);
        assert_eq!(first["name"], "ledgerful");
        assert_eq!(first["cmd"], "ledgerful doctor");
        assert_eq!(first["rssBytes"], 2_000);
        assert_eq!(first["sample"], 0);
        assert_eq!(first["tick"], 1);
        assert_eq!(
            first["startTime"], 0,
            "with no start times supplied the row records 0, which disables edge validation"
        );
    }

    #[test]
    fn rss_trace_writer__create__truncates_a_previous_trace_and_creates_parents() {
        let tmp = tempfile::tempdir().expect("tempdir");
        // Fresh nested path: `create` itself must build the parents.
        let path = tmp.path().join("a").join("b").join("trace.jsonl");
        RssTraceWriter::create(&path, 42).expect("create trace");
        assert!(path.exists(), "create must make missing parent dirs");
        fs::write(&path, "stale line that must not survive\n").expect("seed stale trace");

        RssTraceWriter::create(&path, 42).expect("recreate trace");

        let text = fs::read_to_string(&path).expect("read trace");
        assert!(
            !text.contains("stale"),
            "create must truncate a previous trace: {text}"
        );
        assert!(
            text.starts_with("{\"kind\":\"rssTrace\","),
            "header must be the first line: {text}"
        );
        assert!(text.contains("\"rootPid\":42"), "{text}");
    }

    #[test]
    fn rss_trace_writer__two_appended_samples__keep_both() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("trace.jsonl");
        RssTraceWriter::create(&path, 7).expect("create trace");

        let rows = [(11_u32, Some(7_u32), 1_000_u64)];
        for sample in 0..2_u32 {
            let mut writer = RssTraceWriter::open_append(&path).expect("append trace");
            let mut folded = SamplerSample::default();
            observe_tick(
                TickObservation {
                    counted: &rows,
                    starts: &BTreeMap::new(),
                    sample_index: sample,
                    tick: 1,
                },
                &|_| "child".to_string(),
                &|_| "git status".to_string(),
                &mut folded,
                Some(&mut writer),
            )
            .expect("traced tick");
            writer.flush().expect("flush");
        }

        let text = fs::read_to_string(&path).expect("read trace");
        let samples = text
            .lines()
            .skip(1)
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line).expect("trace row")["sample"]
                    .as_u64()
                    .expect("sample field")
            })
            .collect::<Vec<_>>();
        assert_eq!(samples, vec![0, 1], "both samples must be retained: {text}");
    }

    /// Spawn a child that outlives several sampler ticks, portably.
    fn spawn_slow_child() -> std::process::Child {
        if cfg!(windows) {
            Command::new("cmd")
                .args(["/C", "ping", "-n", "3", "127.0.0.1"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn child")
        } else {
            Command::new("sleep")
                .arg("1")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn child")
        }
    }

    #[test]
    fn memory_sampler__traced__writes_named_rows_for_a_live_child() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("trace.jsonl");
        RssTraceWriter::create(&path, std::process::id()).expect("trace header");

        let mut child = spawn_slow_child();
        let sampler = MemorySampler::start_traced(std::process::id(), 0, &path)
            .expect("start traced sampler");
        std::thread::sleep(SAMPLER_TICK * 4);
        let sample = sampler.stop_and_join().expect("traced sampler");
        let _ = child.wait();

        assert!(
            sample.ticks >= 1,
            "a live child must be observed at least once"
        );
        let text = fs::read_to_string(&path).expect("read trace");
        let rows = text
            .lines()
            .skip(1)
            .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("trace row"))
            .collect::<Vec<_>>();
        assert!(
            !rows.is_empty(),
            "a traced live run must write rows, got: {text}"
        );
        assert!(
            rows.iter()
                .any(|row| row["rssBytes"].as_u64().unwrap_or(0) > 0),
            "traced rows must carry a working set: {text}"
        );
        assert!(
            rows.iter()
                .any(|row| !row["name"].as_str().unwrap_or_default().is_empty()),
            "traced rows must name the process, or the peak is not attributable: {text}"
        );
        assert!(
            rows.iter().all(|row| row["sample"] == 0),
            "one sample must be tagged sample 0: {text}"
        );
        assert!(
            rows.iter()
                .any(|row| !row["cmd"].as_str().unwrap_or_default().is_empty()),
            "traced rows must carry a command line or exe path: {text}"
        );
        assert!(
            rows.iter()
                .any(|row| row["startTime"].as_u64().unwrap_or(0) > 0),
            "traced rows must carry start times so a reader can audit the walk: {text}"
        );
    }

    #[test]
    fn memory_sampler__trace_write_error__surfaces_from_stop_and_join() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("trace.jsonl");
        fs::write(&path, "{}\n").expect("seed");

        // A read-only handle: every row write fails, so the sampler thread must
        // return Err rather than dropping rows silently.
        let readonly = fs::File::open(&path).expect("open read-only");
        let writer = RssTraceWriter::from_file(readonly);

        let mut child = spawn_slow_child();
        let sampler =
            MemorySampler::start_with_trace(std::process::id(), Duration::ZERO, Some((0, writer)));
        std::thread::sleep(SAMPLER_TICK * 4);
        let outcome = sampler.stop_and_join();
        let _ = child.wait();

        assert!(
            outcome.is_err(),
            "a trace write failure must fail the run instead of losing rows"
        );
    }

    #[test]
    fn same_path__cleans_dot_segments__and_drive_relative_is_rejected() {
        assert!(same_path(Path::new("a/b.json"), Path::new("a/./b.json")));
        assert!(same_path(Path::new("a/x/../b.json"), Path::new("a/b.json")));
        assert!(!same_path(Path::new("a/b.json"), Path::new("a/c.json")));
        #[cfg(windows)]
        {
            assert!(
                reject_drive_relative(Path::new("C:out.json")),
                "a drive-relative path resolves against the CWD, not the engine root"
            );
            assert!(!reject_drive_relative(Path::new("C:\\out.json")));
            assert!(!reject_drive_relative(Path::new("out.json")));
            assert!(
                same_path(Path::new("C:\\Tmp\\A.json"), Path::new("c:\\tmp\\a.json")),
                "Windows paths are case-insensitive"
            );
        }
        #[cfg(not(windows))]
        assert!(!reject_drive_relative(Path::new("C:out.json")));
    }

    #[test]
    fn workload_bench_report__rss_trace__adds_no_receipt_field() {
        // The trace is diagnostic only. Pin the receipt's key set so a future
        // trace field cannot silently change a budgeted document.
        let report = WorkloadBenchReport {
            schema_version: SCHEMA_VERSION,
            kind: KIND_WORKLOAD_BENCH,
            workload: "doctor-warm",
            build_sha: "sha",
            git_head: "head",
            n: 1,
            samples_ms: &[1],
            observed_ms: &[1],
            p50_ms: 1,
            p95_ms: 1,
            start_state: "warm",
            fixture_id: "1:abc",
            fixture_files: 1,
            fixture_commits: 0,
            fixture_root_commit: None,
            child_args: &["doctor"],
            host_class: "unspecified",
            peak_rss_bytes: Some(1),
            rss_ticks: 1,
            rss_measured_samples: 1,
            sampler_wall_ms: 0,
            setup_ms: None,
            warmup_ms: None,
            os: "windows",
            target_triple: "x86_64-pc-windows-msvc",
            comparable: true,
        };
        let value = serde_json::to_value(&report).expect("serialize report");
        let mut keys = value
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "buildSha",
                "childArgs",
                "comparable",
                "fixtureCommits",
                "fixtureFiles",
                "fixtureId",
                "fixtureRootCommit",
                "gitHead",
                "hostClass",
                "kind",
                "n",
                "observedMs",
                "os",
                "p50Ms",
                "p95Ms",
                "peakRssBytes",
                "rssMeasuredSamples",
                "rssTicks",
                "samplerWallMs",
                "samplesMs",
                "schemaVersion",
                "setupMs",
                "startState",
                "targetTriple",
                "warmupMs",
                "workload",
            ],
            "rssTrace must never appear on the receipt"
        );
        assert!(!value.as_object().expect("object").contains_key("rssTrace"));
    }

    #[test]
    fn fixture_provenance__unborn_fixture__zero_commits_and_null_root() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let status = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(tmp.path())
            .status()
            .expect("git init");
        assert!(status.success());
        let provenance = fixture_provenance(tmp.path()).expect("provenance");
        assert_eq!(provenance.commits, 0);
        assert_eq!(provenance.root_commit, None);
    }

    #[test]
    fn fixture_provenance__two_roots__null_root_but_commit_count() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        for args in [
            vec!["init", "--quiet"],
            vec!["config", "user.email", "bench@example.invalid"],
            vec!["config", "user.name", "bench"],
        ] {
            let status = Command::new("git")
                .args(&args)
                .current_dir(dir)
                .status()
                .expect("git");
            assert!(status.success());
        }
        fs::write(dir.join("a.txt"), "a\n").expect("write a");
        for args in [vec!["add", "a.txt"], vec!["commit", "-m", "root a"]] {
            let status = Command::new("git")
                .args(&args)
                .current_dir(dir)
                .status()
                .expect("git");
            assert!(status.success());
        }
        let first_branch = String::from_utf8_lossy(
            &Command::new("git")
                .args(["symbolic-ref", "--short", "HEAD"])
                .current_dir(dir)
                .output()
                .expect("symbolic-ref")
                .stdout,
        )
        .trim()
        .to_string();
        let status = Command::new("git")
            .args(["checkout", "--orphan", "second"])
            .current_dir(dir)
            .status()
            .expect("git checkout");
        assert!(status.success());
        fs::write(dir.join("b.txt"), "b\n").expect("write b");
        for args in [vec!["add", "b.txt"], vec!["commit", "-m", "root b"]] {
            let status = Command::new("git")
                .args(&args)
                .current_dir(dir)
                .status()
                .expect("git");
            assert!(status.success());
        }
        // Merge the unrelated root into HEAD so HEAD history really has two roots.
        let status = Command::new("git")
            .args(["checkout", "--quiet", &first_branch])
            .current_dir(dir)
            .status()
            .expect("git checkout first");
        assert!(status.success());
        let status = Command::new("git")
            .args([
                "merge",
                "--allow-unrelated-histories",
                "--no-edit",
                "second",
            ])
            .current_dir(dir)
            .status()
            .expect("git merge");
        assert!(status.success());
        let provenance = fixture_provenance(dir).expect("provenance");
        assert_eq!(provenance.commits, 3, "two roots plus the merge commit");
        assert_eq!(provenance.root_commit, None);
    }

    #[test]
    fn fixture_provenance__single_root__trimmed_full_sha() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        for args in [
            vec!["init", "--quiet"],
            vec!["config", "user.email", "bench@example.invalid"],
            vec!["config", "user.name", "bench"],
        ] {
            let status = Command::new("git")
                .args(&args)
                .current_dir(dir)
                .status()
                .expect("git");
            assert!(status.success());
        }
        fs::write(dir.join("a.txt"), "a\n").expect("write a");
        for args in [vec!["add", "a.txt"], vec!["commit", "-m", "root"]] {
            let status = Command::new("git")
                .args(&args)
                .current_dir(dir)
                .status()
                .expect("git");
            assert!(status.success());
        }
        let provenance = fixture_provenance(dir).expect("provenance");
        assert_eq!(provenance.commits, 1);
        let root = provenance.root_commit.expect("single root");
        assert!(
            root.len() == 40 || root.len() == 64,
            "a git sha is 40 (sha1) or 64 (sha256) hex characters, got {}",
            root.len()
        );
        assert!(
            root.chars().all(|c| c.is_ascii_hexdigit()) && !root.contains(['\r', '\n']),
            "root must be a trimmed hex sha: {root:?}"
        );
    }

    #[test]
    fn ensure_warm_state_tree__fresh_fixture__creates_only_the_tree() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let fixture = tmp.path();
        fs::create_dir_all(fixture.join(".git")).expect("git dir");
        ensure_warm_state_tree(fixture).expect("state tree");
        let mut entries = fs::read_dir(fixture.join(".ledgerful"))
            .expect("read .ledgerful")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect::<Vec<_>>();
        entries.sort();
        assert_eq!(
            entries,
            vec!["docs", "logs", "reports", "search_index", "state", "tmp"],
            "only directories are pre-created; no file and no child run has happened"
        );
        for entry in &entries {
            assert!(
                fixture.join(".ledgerful").join(entry).is_dir(),
                "{entry} must be a directory"
            );
        }
    }

    #[test]
    fn memory_sampler_stop_is_interruptible() {
        let sampler = MemorySampler::start(std::process::id());
        let started = Instant::now();
        let sample = sampler.stop_and_join().expect("sampler thread");
        assert!(
            started.elapsed() < SAMPLER_TICK,
            "stop_and_join must not block out the sampler tick"
        );
        assert_eq!(sample.ticks, 0, "an immediate stop observes no tick");
        assert_eq!(sample.peak_bytes, None);
    }

    #[test]
    fn memory_sampler__no_such_runner__no_coverage() {
        // A pid that cannot have children: the shared test process may own
        // children spawned by sibling tests, so "childless" is not a property of
        // this process.
        let sampler = MemorySampler::start(u32::MAX - 1);
        std::thread::sleep(SAMPLER_TICK * 3);
        let sample = sampler.stop_and_join().expect("sampler thread");
        assert_eq!(
            sample.ticks, 0,
            "a tick with no live descendant is not RSS coverage"
        );
        assert_eq!(sample.peak_bytes, None);
        assert!(
            sample.wall_us <= SAMPLER_TICK.as_micros() as u64 * 30,
            "three ticks of refresh cost must stay well under 30 ticks"
        );
        assert!(
            sample.wall_us > 0,
            "sub-millisecond refreshes must accumulate in micros, not truncate to zero"
        );
    }

    #[test]
    fn sample_clock__delayed_sampler_stop__excludes_join_wait() {
        // A deliberately slow stop: the sample clock is captured before the
        // join, so the wait must not enter `observedMs`.
        let sampler =
            MemorySampler::start_with_delay(std::process::id(), Duration::from_millis(300));
        let started = Instant::now();
        let (ms, _sample) = finish_sample(started, sampler).expect("sampler thread");
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(300),
            "the stop must really have been delayed"
        );
        assert!(
            ms < 100,
            "the join wait must not enter the sample clock, got {ms} ms"
        );
    }

    #[test]
    fn memory_sampler__live_child__observes_its_working_set() {
        let mut child = if cfg!(windows) {
            Command::new("cmd")
                .args(["/C", "ping", "-n", "3", "127.0.0.1"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn child")
        } else {
            Command::new("sleep")
                .arg("1")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn child")
        };
        let sampler = MemorySampler::start(std::process::id());
        std::thread::sleep(SAMPLER_TICK * 4);
        let sample = sampler.stop_and_join().expect("sampler thread");
        // Let the child exit on its own so the test leaves nothing running.
        let _ = child.wait();
        assert!(
            sample.ticks >= 1,
            "a live child must be observed at least once"
        );
        assert!(
            sample.peak_bytes.is_some_and(|bytes| bytes > 0),
            "a live child must contribute a positive working set"
        );
    }
}
