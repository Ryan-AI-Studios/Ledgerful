//! Shared process-group / Job Object spawn + bounded wait + kill.
//!
//! Extracted from the proven federation pattern (`federated/scanner.rs`) so
//! verify, validators, and federation share one implementation. On Unix the
//! child is a process-group leader; on Windows it runs in a Job Object. Timeout
//! kills the whole group so grandchildren do not leak.

use process_wrap::std::*;
use std::io;
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};
use thiserror::Error;

/// Grace period after a successful wait to best-effort reap already-exited
/// grandchildren without risking a hang on a stuck one.
const REAP_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Error)]
pub enum GroupedProcessError {
    #[error("failed to spawn process: {0}")]
    Spawn(#[source] io::Error),
    #[error("failed waiting for process: {0}")]
    Wait(#[source] io::Error),
    #[error("process timed out after {timeout:?}")]
    Timeout {
        timeout: Duration,
        /// Kill/reap diagnostics when the group kill path partially fails.
        detail: String,
        /// Captured stderr from `spawn_wait_grouped_captured`; empty for
        /// `spawn_wait_grouped` (no pipes).
        stderr: String,
    },
}

/// Spawn `command` as a process-group/job leader and wait up to `timeout`.
///
/// On success, performs a short non-blocking reap grace. On timeout, kills the
/// whole group/job and reaps.
pub fn spawn_wait_grouped(
    command: Command,
    timeout: Duration,
) -> Result<ExitStatus, GroupedProcessError> {
    let mut wrapped = CommandWrap::from(command);
    #[cfg(unix)]
    {
        wrapped.wrap(ProcessGroup::leader());
    }
    #[cfg(windows)]
    {
        wrapped.wrap(JobObject);
    }

    let mut child = wrapped.spawn().map_err(GroupedProcessError::Spawn)?;

    let waited = {
        // SAFETY: `try_inner_child_mut()` returns the native `std::process::Child`
        // held by the `process-wrap` wrapper. The child was just spawned and not
        // yet moved or consumed, so the inner reference is valid for this
        // `wait_timeout` call. The borrow ends with this block, before the
        // timeout arm uses `child` again.
        // NOTE: `wait_timeout` only reaps the IMMEDIATE child. The wrapper's
        // own `wait()` is what reaps the whole process group (Unix:
        // `waitpid(-pgid)`) or Job Object (Windows: `wait_on_job`).
        // Legitimate: process-wrap API requires unsafe to access inner Child.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let native = match unsafe { child.try_inner_child_mut() } {
            Some(native) => native,
            None => {
                return Err(GroupedProcessError::Wait(io::Error::other(
                    "process-wrap wrapper chain has no native Child",
                )));
            }
        };
        wait_timeout::ChildExt::wait_timeout(native, timeout)
    };
    let status = match waited.map_err(GroupedProcessError::Wait)? {
        Some(status) => {
            // The immediate child exited. Grandchildren may still be running.
            // Use a BOUNDED non-blocking reap loop (`try_wait`) for a short
            // grace period. The wrapper's blocking `wait()` would loop until
            // ALL group members exit — right on the timeout path (after kill)
            // but would hang on the success path if a grandchild is stuck.
            let reap_start = Instant::now();
            while reap_start.elapsed() < REAP_GRACE {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                    Err(_) => break,
                }
            }
            status
        }
        None => {
            let kill_err = child.start_kill().err();
            let reap_err = child.wait().err();
            let mut detail = String::new();
            if let Some(e) = kill_err {
                detail.push_str(&format!("process-group kill failed ({e:?}); "));
            }
            if let Some(e) = reap_err {
                detail.push_str(&format!("process reap failed ({e:?})"));
            }
            return Err(GroupedProcessError::Timeout {
                timeout,
                detail,
                stderr: String::new(),
            });
        }
    };

    Ok(status)
}

/// Spawn with piped stdout/stderr, wait with timeout under a process group,
/// and return exit status plus captured output. Used by verify boundary and
/// validators so timeout kills the whole process tree.
pub fn spawn_wait_grouped_captured(
    mut command: Command,
    timeout: Duration,
    max_output_bytes: usize,
) -> Result<CapturedGrouped, GroupedProcessError> {
    use std::thread;

    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());

    let mut wrapped = CommandWrap::from(command);
    #[cfg(unix)]
    {
        wrapped.wrap(ProcessGroup::leader());
    }
    #[cfg(windows)]
    {
        wrapped.wrap(JobObject);
    }

    let mut child = wrapped.spawn().map_err(GroupedProcessError::Spawn)?;

    // `stdout()` / `stderr()` pass through to the native child. No `unsafe`.
    let stdout_handle = child
        .stdout()
        .take()
        .map(|stdout| thread::spawn(move || read_capped(stdout, max_output_bytes)));
    let stderr_handle = child
        .stderr()
        .take()
        .map(|stderr| thread::spawn(move || read_capped(stderr, max_output_bytes)));

    let waited = {
        // SAFETY: `try_inner_child_mut()` returns the native `std::process::Child`
        // held by the `process-wrap` wrapper. The borrow ends with this block,
        // before the timeout arm uses `child` again.
        // NOTE: `wait_timeout` only reaps the IMMEDIATE child. The wrapper's
        // own `wait()` is what reaps the whole process group (Unix:
        // `waitpid(-pgid)`) or Job Object (Windows: `wait_on_job`).
        // Legitimate: process-wrap API requires unsafe to access inner Child.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let native = match unsafe { child.try_inner_child_mut() } {
            Some(native) => native,
            None => {
                return Err(GroupedProcessError::Wait(io::Error::other(
                    "process-wrap wrapper chain has no native Child",
                )));
            }
        };
        wait_timeout::ChildExt::wait_timeout(native, timeout)
    };
    let status = match waited.map_err(GroupedProcessError::Wait)? {
        Some(status) => {
            let reap_start = Instant::now();
            while reap_start.elapsed() < REAP_GRACE {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                    Err(_) => break,
                }
            }
            status
        }
        None => {
            let kill_err = child.start_kill().err();
            let reap_err = child.wait().err();
            let _ = join_reader(stdout_handle);
            let captured_stderr = join_reader(stderr_handle);
            let mut detail = String::new();
            if let Some(e) = kill_err {
                detail.push_str(&format!("process-group kill failed ({e:?}); "));
            }
            if let Some(e) = reap_err {
                detail.push_str(&format!("process reap failed ({e:?})"));
            }
            return Err(GroupedProcessError::Timeout {
                timeout,
                detail,
                stderr: captured_stderr.output,
            });
        }
    };

    let stdout = join_reader(stdout_handle);
    let stderr = join_reader(stderr_handle);
    let truncated = stdout.truncated || stderr.truncated;

    Ok(CapturedGrouped {
        status,
        stdout: stdout.output,
        stderr: stderr.output,
        truncated,
    })
}

#[derive(Debug)]
pub struct CapturedGrouped {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

#[derive(Debug, Default)]
struct CapturedOutput {
    output: String,
    truncated: bool,
}

fn read_capped(mut reader: impl std::io::Read, max_output_bytes: usize) -> CapturedOutput {
    let mut output = Vec::new();
    let mut truncated = false;
    let mut buffer = [0_u8; 8192];

    loop {
        let bytes_read = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(bytes_read) => bytes_read,
            Err(_) => break,
        };

        let remaining = max_output_bytes.saturating_sub(output.len());
        if remaining > 0 {
            let bytes_to_store = bytes_read.min(remaining);
            output.extend_from_slice(&buffer[..bytes_to_store]);
        }
        if bytes_read > remaining {
            truncated = true;
        }
    }

    CapturedOutput {
        output: String::from_utf8_lossy(&output).to_string(),
        truncated,
    }
}

fn join_reader(reader: Option<std::thread::JoinHandle<CapturedOutput>>) -> CapturedOutput {
    reader
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn grouped_fast_success() {
        let cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/c", "exit", "0"]);
            c
        } else {
            Command::new("true")
        };
        let status = spawn_wait_grouped(cmd, Duration::from_secs(5)).expect("spawn");
        assert!(status.success());
    }

    #[test]
    fn grouped_timeout_kills() {
        let cmd = if cfg!(windows) {
            let mut c = Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        } else {
            let mut c = Command::new("sleep");
            c.arg("30");
            c
        };
        let start = Instant::now();
        let err = spawn_wait_grouped(cmd, Duration::from_millis(400)).unwrap_err();
        assert!(
            matches!(
                err,
                GroupedProcessError::Timeout {
                    stderr: ref s,
                    ..
                } if s.is_empty()
            ),
            "expected timeout with empty stderr, got {err:?}"
        );
        // Timeout is the invariant. The wall only catches a hung reap and
        // must stay well below ping -n 30 (~29s) / sleep 30.
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "timeout path too slow: {:?}",
            start.elapsed()
        );
    }

    /// Best-effort grandchild reaping: spawn a shell that backgrounds a long
    /// sleep, then timeout-kill the group. Platform-gated; OS scheduling may
    /// leave orphans briefly, so we only assert the parent path returns Timeout.
    #[test]
    fn grouped_timeout_on_shell_with_child() {
        let cmd = if cfg!(windows) {
            // cmd starts ping as a child; Job Object should cover it.
            let mut c = Command::new("cmd");
            c.args(["/C", "ping -n 60 127.0.0.1"]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", "sleep 60"]);
            c
        };
        let err = spawn_wait_grouped(cmd, Duration::from_millis(500)).unwrap_err();
        assert!(matches!(err, GroupedProcessError::Timeout { .. }));
    }

    #[test]
    fn grouped_captured_timeout_includes_stderr() {
        let cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args([
                "/C",
                "echo bench-timeout-stderr 1>&2 & ping -n 30 127.0.0.1",
            ]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", "echo bench-timeout-stderr >&2; sleep 30"]);
            c
        };
        let err =
            spawn_wait_grouped_captured(cmd, Duration::from_millis(800), 1024 * 1024).unwrap_err();
        match err {
            GroupedProcessError::Timeout { stderr, .. } => {
                assert!(
                    stderr.contains("bench-timeout-stderr"),
                    "timeout must carry child stderr, got {stderr:?}"
                );
            }
            other => panic!("expected Timeout, got {other:?}"),
        }
    }

    fn marker_len(path: &std::path::Path) -> u64 {
        std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
    }

    fn poll_until(bound: Duration, mut pred: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        loop {
            if pred() {
                return true;
            }
            if start.elapsed() >= bound {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn poll_size_stable(path: &std::path::Path, bound: Duration) -> (u64, bool) {
        let start = Instant::now();
        let mut last = marker_len(path);
        let mut quiet_since = Instant::now();
        while start.elapsed() < bound {
            std::thread::sleep(Duration::from_millis(50));
            let now = marker_len(path);
            if now != last {
                last = now;
                quiet_since = Instant::now();
            } else if quiet_since.elapsed() >= Duration::from_millis(400) {
                return (last, true);
            }
        }
        (last, quiet_since.elapsed() >= Duration::from_millis(400))
    }

    /// Paths and script for the PowerShell heartbeat helper shared by the
    /// readiness test and the startup-failure test.
    #[cfg(windows)]
    struct HeartbeatHelper {
        script: std::path::PathBuf,
        marker: std::path::PathBuf,
        started: std::path::PathBuf,
        error: std::path::PathBuf,
    }

    /// Write the PowerShell helper that records readiness and a terminating
    /// write error. The paths are passed explicitly: the previous script derived
    /// them with `"$path.started"`, which wrote `heartbeat.txt.started` while
    /// Rust read `heartbeat.started`, so a real startup failure produced no
    /// diagnostic. `-ErrorAction Stop` makes a failed `Set-Content`/`Add-Content`
    /// reach the `catch` block instead of continuing as a non-terminating error.
    #[cfg(windows)]
    fn write_heartbeat_helper(
        dir: &std::path::Path,
        marker: std::path::PathBuf,
    ) -> HeartbeatHelper {
        let script = dir.join("heartbeat.ps1");
        let started = dir.join("heartbeat.started");
        let error = dir.join("heartbeat.err");
        std::fs::write(
            &script,
            "$path = $args[0]\n\
             $started = $args[1]\n\
             $errPath = $args[2]\n\
             try {\n\
             Set-Content -LiteralPath $started -Value 'started' -ErrorAction Stop\n\
             while ($true) { Add-Content -LiteralPath $path -Value 'x' -ErrorAction Stop; Start-Sleep -Milliseconds 100 }\n\
             } catch {\n\
             try { $_ | Out-File -LiteralPath $errPath -Encoding utf8 } catch {}\n\
             exit 1\n\
             }\n",
        )
        .unwrap();
        HeartbeatHelper {
            script,
            marker,
            started,
            error,
        }
    }

    /// Hang guard for one helper run (0626). A healthy cold `powershell.exe` start
    /// takes about 11 s on a loaded runner (see the readiness test below), and the
    /// hosted failures sat at the old 30 s cap; this is a hang guard, not a
    /// latency bound. nextest only labels a longer test SLOW.
    #[cfg(windows)]
    const HEARTBEAT_HELPER_TIMEOUT: Duration = Duration::from_secs(120);

    /// Run the helper under a bounded grouped wait so a regression fails fast
    /// instead of hanging, and with an explicit error path. On failure the panic
    /// names the run and shows whether the helper got as far as `started`.
    #[cfg(windows)]
    fn run_heartbeat_helper(
        label: &str,
        helper: &HeartbeatHelper,
        error_path: &std::path::Path,
    ) -> CapturedGrouped {
        let mut c = Command::new("cmd");
        c.args([
            "/C",
            "powershell",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&helper.script)
        .arg(&helper.marker)
        .arg(&helper.started)
        .arg(error_path);
        match spawn_wait_grouped_captured(c, HEARTBEAT_HELPER_TIMEOUT, 64 * 1024) {
            Ok(output) => output,
            Err(error) => panic!(
                "run heartbeat helper ({label}) failed: {error:?}; started={} ({}), \
                 error_file={} ({}) contents={:?}",
                helper.started.is_file(),
                helper.started.display(),
                error_path.is_file(),
                error_path.display(),
                std::fs::read_to_string(error_path).ok(),
            ),
        }
    }

    /// The helper's own diagnostics must land on the paths Rust reads. A missing
    /// parent for the marker makes the loop fail after `heartbeat.started` is
    /// written, so this exercises the exact failure path that used to be silent.
    /// A second run makes the error path itself unwritable: the helper must still
    /// exit non-zero instead of falling off the end of `catch` with status 0.
    #[cfg(windows)]
    #[test]
    fn heartbeat_helper_reports_a_startup_write_failure() {
        let dir = tempfile::tempdir().unwrap();
        let helper =
            write_heartbeat_helper(dir.path(), dir.path().join("missing").join("heartbeat.txt"));

        let output = run_heartbeat_helper("first", &helper, &helper.error);

        assert!(
            !output.status.success(),
            "helper must exit non-zero after the first write fails"
        );
        assert!(
            helper.started.is_file(),
            "helper must record that PowerShell started"
        );
        let captured = std::fs::read_to_string(&helper.error)
            .expect("helper must capture the write error at the path Rust reads");
        let captured = captured.trim_start_matches('\u{feff}');
        assert!(
            captured.contains("Add-Content"),
            "captured error must name the failed command, got {captured:?}"
        );

        let unwritable_dir = tempfile::tempdir().unwrap();
        let unwritable = write_heartbeat_helper(
            unwritable_dir.path(),
            unwritable_dir.path().join("missing").join("heartbeat.txt"),
        );
        let output = run_heartbeat_helper(
            "unwritable-error-path",
            &unwritable,
            &unwritable_dir.path().join("missing").join("heartbeat.err"),
        );
        assert!(
            !output.status.success(),
            "helper must exit non-zero even when the error file cannot be written"
        );
        assert!(
            unwritable.started.is_file(),
            "helper must record startup before the failing diagnostics write"
        );
    }

    /// 0414 / 0079 F-005: a grandchild heartbeat must stop after the group kill.
    ///
    /// Manual `CommandWrap` + `start_kill` (not `spawn_wait_grouped(..., 2s)`)
    /// so readiness is not racing `wait_timeout` that starts after `spawn()`.
    /// `grouped_timeout_on_shell_with_child` still covers the production
    /// helper's timeout branch.
    ///
    /// Readiness and cleanup are separate assertions. Windows CI caught this
    /// test reporting "grandchild never wrote …" after the full bound, which
    /// said nothing about the group kill: the helper never started, yet the
    /// failure was raised after killing it and the cleanup assertion was never
    /// reached. Readiness now fails first, on its own message, with the
    /// helper's own startup record; the 60s bound tolerates a cold
    /// `powershell.exe` on a loaded runner (a healthy start takes ~11s).
    #[test]
    fn grouped_timeout_stops_grandchild_heartbeat() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("heartbeat.txt");
        let marker_arg = marker.display().to_string();

        #[cfg(windows)]
        let helper = write_heartbeat_helper(dir.path(), marker.clone());

        #[cfg(windows)]
        let cmd = {
            let mut c = Command::new("cmd");
            c.args([
                "/C",
                "powershell",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&helper.script)
            .arg(&helper.marker)
            .arg(&helper.started)
            .arg(&helper.error);
            c
        };

        #[cfg(not(windows))]
        let cmd = {
            let mut c = Command::new("sh");
            c.arg("-c");
            c.arg("while true; do echo x >> \"$1\"; sleep 0.1; done & wait");
            c.arg("sh");
            c.arg(&marker);
            c
        };

        let mut wrapped = CommandWrap::from(cmd);
        #[cfg(unix)]
        {
            wrapped.wrap(ProcessGroup::leader());
        }
        #[cfg(windows)]
        {
            wrapped.wrap(JobObject);
        }

        let mut child = wrapped.spawn().expect("spawn heartbeat");
        let ready = poll_until(Duration::from_secs(60), || marker_len(&marker) > 0);
        if !ready {
            // Read the same paths the helper wrote; a compile-time cfg keeps the
            // Windows-only helper out of the Unix build.
            #[cfg(windows)]
            let (helper_started, helper_error) = (
                std::fs::read_to_string(&helper.started).ok(),
                std::fs::read_to_string(&helper.error).ok(),
            );
            #[cfg(not(windows))]
            let (helper_started, helper_error) = (None::<String>, None::<String>);
            let _ = child.start_kill();
            let _ = child.wait();
            panic!(
                "grandchild never wrote {marker_arg} within 60s — this is a \
                 readiness failure, not a cleanup result (helper_started={helper_started:?}, \
                 helper_error={helper_error:?})"
            );
        }

        child.start_kill().expect("start_kill");
        child.wait().expect("wait");

        let (size_after, stable) = poll_size_stable(&marker, Duration::from_secs(8));
        assert!(
            size_after > 0 && stable,
            "heartbeat still growing after group kill (size={size_after})"
        );
    }
}
