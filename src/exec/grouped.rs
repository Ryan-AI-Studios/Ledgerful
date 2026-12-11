//! Shared process-group / Job Object spawn + bounded wait + kill.
//!
//! Extracted from the proven federation pattern (`federated/scanner.rs`) so
//! verify, validators, and federation share one implementation. On Unix the
//! child is a process-group leader; on Windows it runs in a Job Object. Timeout
//! kills the whole group so grandchildren do not leak.

#[cfg(unix)]
use nix::libc;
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

/// Spawn with pipes and one deadline for both process exit and capture.
///
/// A successful direct child exit is insufficient when a descendant still owns
/// a write end. Poll the two pipes without blocking and close them on timeout.
pub fn spawn_wait_grouped_captured(
    mut command: Command,
    timeout: Duration,
    max_output_bytes: usize,
) -> Result<CapturedGrouped, GroupedProcessError> {
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());

    let mut wrapped = CommandWrap::from(command);
    #[cfg(unix)]
    wrapped.wrap(ProcessGroup::leader());
    #[cfg(windows)]
    wrapped.wrap(JobObject);

    #[cfg(unix)]
    let reaper = start_capture_reaper().map_err(GroupedProcessError::Spawn)?;
    let started = Instant::now();
    let mut child = wrapped.spawn().map_err(GroupedProcessError::Spawn)?;
    let mut stdout_pipe = child.stdout().take();
    let mut stderr_pipe = child.stderr().take();

    let prepared = (|| {
        if let Some(pipe) = &stdout_pipe {
            pipe.prepare_capture()?;
        }
        if let Some(pipe) = &stderr_pipe {
            pipe.prepare_capture()?;
        }
        Ok(())
    })();
    if let Err(error) = prepared {
        drop((stdout_pipe, stderr_pipe));
        let cleanup = stop_capture(
            child,
            started,
            timeout,
            #[cfg(unix)]
            reaper,
        );
        if !cleanup.is_empty() {
            tracing::warn!(
                ?cleanup,
                "Failed to clean up after captured pipe setup error"
            );
        }
        return Err(GroupedProcessError::Wait(error));
    }

    let mut stdout = CapturedOutput::default();
    let mut stderr = CapturedOutput::default();
    let captured = (|| -> io::Result<Option<ExitStatus>> {
        while started.elapsed() < timeout {
            let stdout_progress = stdout.pump(&mut stdout_pipe, max_output_bytes)?;
            if started.elapsed() >= timeout {
                break;
            }
            let stderr_progress = stderr.pump(&mut stderr_pipe, max_output_bytes)?;
            // Keep the Unix leader waitable while pipes are open. Reaping it
            // here would let an empty process group's numeric ID be recycled
            // before timeout cleanup signals the group.
            if started.elapsed() < timeout
                && stdout_pipe.is_none()
                && stderr_pipe.is_none()
                && let Some(status) = native_child(child.as_mut())?.try_wait()?
            {
                return Ok(Some(status));
            }
            if !stdout_progress && !stderr_progress {
                std::thread::sleep(
                    Duration::from_millis(5).min(timeout.saturating_sub(started.elapsed())),
                );
            }
        }
        Ok(None)
    })();

    let pipes_open = stdout_pipe.is_some() || stderr_pipe.is_some();
    drop((stdout_pipe, stderr_pipe));
    match captured {
        Ok(Some(status)) if started.elapsed() < timeout => {
            // Windows can still inspect the owned job after the native child
            // has exited. Retain the existing best-effort grace within the
            // shared deadline for descendants that have closed both pipes.
            #[cfg(windows)]
            if let Err(error) = wait_for_capture_cleanup(
                child.as_mut(),
                REAP_GRACE.min(timeout.saturating_sub(started.elapsed())),
            ) {
                tracing::warn!(%error, "Failed to check captured Windows job cleanup");
            }
            Ok(CapturedGrouped {
                status,
                stdout: stdout.text(),
                stderr: stderr.text(),
                truncated: stdout.truncated || stderr.truncated,
            })
        }
        Ok(Some(_)) => {
            // try_wait reaped the Unix leader. Its numeric group ID may
            // already be reused, so this branch must not signal that group.
            let detail = "direct child exit observed after the capture deadline".to_owned();
            #[cfg(windows)]
            let detail = std::iter::once(detail)
                .chain(stop_capture(child, started, timeout))
                .collect::<Vec<_>>()
                .join("; ");
            Err(GroupedProcessError::Timeout {
                timeout,
                detail,
                stderr: stderr.text(),
            })
        }
        Ok(None) => {
            let mut details = Vec::new();
            if pipes_open {
                details.push("stdout or stderr did not reach EOF before the deadline".to_owned());
            }
            details.extend(stop_capture(
                child,
                started,
                timeout,
                #[cfg(unix)]
                reaper,
            ));
            Err(GroupedProcessError::Timeout {
                timeout,
                detail: details.join("; "),
                stderr: stderr.text(),
            })
        }
        Err(error) => {
            // An external reap may have released the Unix process identity.
            #[cfg(unix)]
            if error.raw_os_error() == Some(libc::ECHILD) {
                return Err(GroupedProcessError::Wait(error));
            }
            let cleanup = stop_capture(
                child,
                started,
                timeout,
                #[cfg(unix)]
                reaper,
            );
            if !cleanup.is_empty() {
                tracing::warn!(?cleanup, "Failed to clean up after captured process error");
            }
            Err(GroupedProcessError::Wait(error))
        }
    }
}

fn native_child(child: &mut dyn ChildWrapper) -> io::Result<&mut std::process::Child> {
    // SAFETY: The wrapper stays alive and the temporary mutable borrow ends
    // before any group or job operation. Only the native direct child is polled.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { child.try_inner_child_mut() }
        .ok_or_else(|| io::Error::other("process-wrap wrapper chain has no native Child"))
}

fn stop_capture(
    mut child: Box<dyn ChildWrapper>,
    started: Instant,
    timeout: Duration,
    #[cfg(unix)] reaper: std::sync::mpsc::Sender<Box<dyn ChildWrapper>>,
) -> Vec<String> {
    let mut details = Vec::new();
    if let Err(error) = child.start_kill() {
        details.push(format!("process-group kill failed ({error:?})"));
    }
    // Reap an already exited child immediately. Any waiting uses the time
    // remaining on the original deadline and never waits for pipe writers.
    let remaining = timeout.saturating_sub(started.elapsed());
    match wait_for_capture_cleanup(child.as_mut(), remaining.min(Duration::from_millis(100))) {
        Ok(true) => {}
        Ok(false) => {
            #[cfg(unix)]
            match reaper.send(child) {
                Ok(()) => details.push("direct child handed to the capture reaper".to_owned()),
                Err(_) => details.push("capture reaper unavailable".to_owned()),
            }
            #[cfg(windows)]
            details.push("Windows job emptiness was not observed before the deadline".to_owned());
            #[cfg(not(any(unix, windows)))]
            details.push("direct child exit was not observed before the deadline".to_owned());
        }
        Err(error) => details.push(format!("process reap failed ({error:?})")),
    }
    details
}

fn wait_for_capture_cleanup(child: &mut dyn ChildWrapper, bound: Duration) -> io::Result<bool> {
    let started = Instant::now();
    loop {
        #[cfg(windows)]
        let job_empty = capture_job_is_empty(child)?;
        #[cfg(not(windows))]
        let job_empty = true;
        if job_empty && native_child(child)?.try_wait()?.is_some() {
            return Ok(true);
        }
        let remaining = bound.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(5).min(remaining));
    }
}

#[cfg(windows)]
fn capture_job_is_empty(child: &dyn ChildWrapper) -> io::Result<bool> {
    use std::any::Any;
    use std::os::windows::io::{AsHandle, AsRawHandle};
    use windows_sys::Win32::System::JobObjects::{
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectBasicAccountingInformation,
        QueryInformationJobObject,
    };

    let job = (child as &dyn Any)
        .downcast_ref::<JobObjectChild>()
        .ok_or_else(|| io::Error::other("captured child has no Windows job wrapper"))?;
    let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    // Query a fixed-size snapshot. The wrapper's try_wait drains completion
    // messages, which can keep arriving while descendants create processes.
    // SAFETY: The job borrow keeps the handle open and the writable buffer
    // has the size and layout required by this information class.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let queried = unsafe {
        QueryInformationJobObject(
            job.job_handle().as_handle().as_raw_handle(),
            JobObjectBasicAccountingInformation,
            std::ptr::from_mut(&mut info).cast(),
            std::mem::size_of_val(&info) as u32,
            std::ptr::null_mut(),
        )
    };
    if queried == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.ActiveProcesses == 0)
}

#[cfg(unix)]
fn start_capture_reaper() -> io::Result<std::sync::mpsc::Sender<Box<dyn ChildWrapper>>> {
    // Reserve cleanup before creating the child so failure to allocate a
    // thread cannot strand it or turn a timeout into a blocking wait.
    let (send, receive) = std::sync::mpsc::channel::<Box<dyn ChildWrapper>>();
    let worker = std::thread::Builder::new()
        .name("capture-reaper".to_owned())
        .spawn(move || {
            // The caller has finished signaling. Wait only on the original
            // direct child, never on its group or inherited pipes.
            if let Ok(mut child) = receive.recv()
                && let Err(error) = native_child(child.as_mut()).and_then(std::process::Child::wait)
            {
                tracing::warn!(%error, "Failed to reap captured process");
            }
        })?;
    drop(worker);
    Ok(send)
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
    bytes: Vec<u8>,
    truncated: bool,
}

impl CapturedOutput {
    fn pump<P: CapturePipe>(&mut self, pipe: &mut Option<P>, limit: usize) -> io::Result<bool> {
        let Some(reader) = pipe.as_mut() else {
            return Ok(false);
        };
        let mut buffer = [0_u8; 8192];
        match reader.read_ready(&mut buffer) {
            Ok(0) => {
                *pipe = None;
                Ok(true)
            }
            Ok(count) => {
                let kept = count.min(limit.saturating_sub(self.bytes.len()));
                self.bytes.extend_from_slice(&buffer[..kept]);
                self.truncated |= kept < count;
                Ok(true)
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

trait CapturePipe: io::Read {
    fn prepare_capture(&self) -> io::Result<()>;
    fn read_ready(&mut self, buffer: &mut [u8]) -> io::Result<usize>;
}

#[cfg(not(any(unix, windows)))]
impl<T: io::Read> CapturePipe for T {
    fn prepare_capture(&self) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "nonblocking process capture is unavailable on this platform",
        ))
    }

    fn read_ready(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(unix)]
impl<T: io::Read + std::os::fd::AsRawFd> CapturePipe for T {
    fn prepare_capture(&self) -> io::Result<()> {
        let fd = self.as_raw_fd();
        // SAFETY: The owned pipe outlives both calls. Preserve its existing
        // flags and add O_NONBLOCK on the read end only.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    fn read_ready(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.read(buffer)
    }
}

#[cfg(windows)]
impl<T: io::Read + std::os::windows::io::AsRawHandle> CapturePipe for T {
    fn prepare_capture(&self) -> io::Result<()> {
        Ok(())
    }

    fn read_ready(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        use windows_sys::Win32::Foundation::{ERROR_BROKEN_PIPE, ERROR_NO_DATA};
        use windows_sys::Win32::System::Pipes::PeekNamedPipe;

        let mut available = 0_u32;
        // SAFETY: The owned read end stays live through the call. We ask for
        // the byte count only and this capture loop is the only reader.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let readable = unsafe {
            PeekNamedPipe(
                self.as_raw_handle(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut available,
                std::ptr::null_mut(),
            )
        };
        if readable == 0 {
            let error = io::Error::last_os_error();
            if matches!(
                error.raw_os_error().map(|code| code as u32),
                Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA)
            ) {
                return Ok(0);
            }
            return Err(error);
        }
        if available == 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let count = buffer.len().min(available as usize);
        self.read(&mut buffer[..count])
    }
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

    const INHERITED_CAPTURE_PIPE_FIXTURE: &str = "LEDGERFUL_TEST_CAPTURE_PIPE_FIXTURE";
    const INHERITED_CAPTURE_PIPE_TEST: &str =
        "exec::grouped::tests::inherited_capture_pipe_fixture";

    #[test]
    #[allow(
        clippy::zombie_processes,
        reason = "The fixture must exit while its descendant holds the pipes; the outer test owns cleanup"
    )]
    fn inherited_capture_pipe_fixture() {
        match std::env::var(INHERITED_CAPTURE_PIPE_FIXTURE).as_deref() {
            Ok("parent") => {
                eprintln!("direct-child-exiting {}", std::process::id());
                // The fixture's descendant inherits both output handles and
                // stays in the process group after this direct parent exits.
                let _descendant = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", INHERITED_CAPTURE_PIPE_TEST, "--nocapture"])
                    .env(INHERITED_CAPTURE_PIPE_FIXTURE, "descendant")
                    .spawn()
                    .unwrap();
            }
            Ok("descendant") => std::thread::sleep(Duration::from_secs(30)),
            #[cfg(windows)]
            Ok("quiet-parent") => {
                let _descendant = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", INHERITED_CAPTURE_PIPE_TEST, "--nocapture"])
                    .env(INHERITED_CAPTURE_PIPE_FIXTURE, "quiet-descendant")
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .unwrap();
            }
            #[cfg(windows)]
            Ok("quiet-descendant") => {
                std::thread::sleep(Duration::from_millis(700));
                let marker = std::env::var_os("LEDGERFUL_TEST_CAPTURE_QUIET_MARKER").unwrap();
                std::fs::write(marker, "quiet descendant finished").unwrap();
            }
            _ => {}
        }
    }

    #[cfg(windows)]
    #[test]
    fn capture_waits_for_job_member_without_captured_output_handles() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("quiet-descendant-finished");
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", INHERITED_CAPTURE_PIPE_TEST, "--nocapture"])
            .env(INHERITED_CAPTURE_PIPE_FIXTURE, "quiet-parent")
            .env("LEDGERFUL_TEST_CAPTURE_QUIET_MARKER", &marker);
        let output = spawn_wait_grouped_captured(command, Duration::from_secs(10), 1024)
            .expect("capture quiet fixture");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            std::fs::read_to_string(marker).unwrap(),
            "quiet descendant finished"
        );
    }

    #[test]
    fn capture_deadline_covers_descendant_holding_pipes_after_direct_exit() {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", INHERITED_CAPTURE_PIPE_TEST, "--nocapture"])
            .env(INHERITED_CAPTURE_PIPE_FIXTURE, "parent");
        let timeout = Duration::from_secs(10);
        let start = Instant::now();
        let error = spawn_wait_grouped_captured(command, timeout, 1024 * 1024).unwrap_err();
        assert!(start.elapsed() < timeout + Duration::from_secs(2));
        match error {
            GroupedProcessError::Timeout { detail, stderr, .. } => {
                assert!(
                    detail.contains("did not reach EOF before the deadline"),
                    "{detail}"
                );
                assert!(stderr.contains("direct-child-exiting"), "{stderr}");
                #[cfg(unix)]
                {
                    let pid = stderr
                        .split_once("direct-child-exiting ")
                        .unwrap()
                        .1
                        .split_whitespace()
                        .next()
                        .unwrap()
                        .parse::<libc::pid_t>()
                        .unwrap();
                    // SAFETY: This is the fixture's direct child PID. Only
                    // check whether this process still has a child to reap.
                    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                    let waited = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
                    assert_eq!(waited, -1, "capture did not reap direct child {pid}");
                    assert_eq!(
                        io::Error::last_os_error().raw_os_error(),
                        Some(libc::ECHILD)
                    );
                }
            }
            other => panic!("expected capture Timeout, got {other:?}"),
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
