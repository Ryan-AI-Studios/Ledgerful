use miette::{Diagnostic, Result};
use std::collections::BTreeSet;
use std::path::PathBuf;
use thiserror::Error;

/// Built-in toolchain allowlist used by [`ProcessPolicy::default`] and
/// [`crate::config::model::VerifyConfig::effective_process_policy`].
///
/// Includes common build/test toolchains plus Windows `.exe`/`.cmd`/`.bat`
/// basename variants so path-resolved shims still match.
pub fn builtin_allowed_commands() -> Vec<String> {
    const BASES: &[&str] = &[
        "cargo",
        "npm",
        "pnpm",
        "yarn",
        "npx",
        "node",
        "bun",
        "deno",
        "python",
        "python3",
        "pytest",
        "pip",
        "go",
        "make",
        "git",
        // SCIP indexers spawned by `index --auto-scip` (0095). Operators can
        // still deny via verify.denied_commands.
        "rust-analyzer",
        "scip-typescript",
        "scip-python",
    ];
    let mut out = Vec::with_capacity(BASES.len() * 4);
    for base in BASES {
        out.push((*base).to_string());
        out.push(format!("{base}.exe"));
        out.push(format!("{base}.cmd"));
        out.push(format!("{base}.bat"));
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessPolicy {
    pub allowed_commands: Vec<String>,
    pub denied_commands: Vec<String>,
    pub default_timeout_secs: u64,
    /// When true, an empty allowlist means no commands are permitted.
    /// Defaults to true (fail-closed) with a non-empty built-in allowlist.
    pub strict: bool,
}

impl Default for ProcessPolicy {
    fn default() -> Self {
        Self {
            allowed_commands: builtin_allowed_commands(),
            denied_commands: Vec::new(),
            default_timeout_secs: 300,
            strict: true,
        }
    }
}

#[derive(Debug, Error, Diagnostic)]
pub enum ProcessPolicyError {
    /// Three-part diagnostic: blocked command, reason, and how to permit the
    /// command (spec §3.4b).
    #[error("Command '{command}' is denied by process policy ({reason}).\n{fix_snippet}")]
    #[diagnostic(code(ledgerful::process_policy::denied))]
    Denied {
        command: String,
        reason: String,
        fix_snippet: String,
    },
}

impl ProcessPolicyError {
    /// Build a denial for an un-allowlisted / denied executable (verify path).
    pub fn denied(command: impl Into<String>, reason: impl Into<String>) -> Self {
        let command = command.into();
        let reason = reason.into();
        let fix_snippet = add_by_hand(&command);
        Self::Denied {
            command,
            reason,
            fix_snippet,
        }
    }

    /// Build a denial with an explicit remediation snippet (non-verify surfaces).
    pub fn denied_with_fix(
        command: impl Into<String>,
        reason: impl Into<String>,
        fix_snippet: impl Into<String>,
    ) -> Self {
        Self::Denied {
            command: command.into(),
            reason: reason.into(),
            fix_snippet: fix_snippet.into(),
        }
    }

    /// Build a denial for config-declared shell steps when the flag is off.
    pub fn shell_steps_disabled(command: impl Into<String>) -> Self {
        let command = command.into();
        Self::Denied {
            command,
            reason: "shell_steps_disabled".to_string(),
            fix_snippet:
                "To allow shell steps, run:\n  ledgerful config set verify.allow_shell_steps=true"
                    .to_string(),
        }
    }
}

/// `ledgerful init` writes a `[verify]` table already, and a second one makes
/// the file invalid.
fn add_by_hand(command: &str) -> String {
    format!(
        "To allow this command, add \"{command}\" to `allowed_commands` below the `[verify]` line of config.toml."
    )
}

/// A `config set` that allows `command` and keeps the user's own entries. The
/// built-in programs stay allowed without being listed.
fn allow_fix(command: &str, allowed: &[String]) -> String {
    let built_in = builtin_allowed_commands();
    let mut names: Vec<&str> = allowed
        .iter()
        .map(String::as_str)
        .filter(|name| !built_in.iter().any(|b| b == name))
        .collect();
    names.push(command);
    // These would change inside the quotes of TOML or of a shell.
    let unsafe_name = |name: &&str| {
        name.contains(['\'', '"', '$', '`', '%', '!', '\r', '\n']) || name.contains("\\\\")
    };
    if names.iter().any(unsafe_name) {
        return add_by_hand(command);
    }
    format!(
        "To allow this command, run:\n  ledgerful config set \"verify.allowed_commands=['{}']\"",
        names.join("', '")
    )
}

pub fn check_policy(command: &str, policy: &ProcessPolicy) -> Result<(), ProcessPolicyError> {
    check_policy_with(command, policy, &resolve_executable)
}

fn check_policy_with(
    command: &str,
    policy: &ProcessPolicy,
    resolve: &dyn Fn(&str) -> Option<PathBuf>,
) -> Result<(), ProcessPolicyError> {
    let normalized = command.trim();

    if matches_any(normalized, &policy.denied_commands, resolve) {
        // A denial wins over `allowed_commands`.
        return Err(ProcessPolicyError::denied_with_fix(
            normalized,
            "explicitly denied",
            "To allow this command, remove it from `denied_commands` below the `[verify]` line of config.toml.",
        ));
    }

    if policy.allowed_commands.is_empty() {
        if policy.strict {
            return Err(ProcessPolicyError::denied_with_fix(
                normalized,
                "not in allowed_commands (strict policy with empty allowlist)",
                allow_fix(normalized, &[]),
            ));
        }
        return Ok(());
    }

    if matches_any(normalized, &policy.allowed_commands, resolve) {
        Ok(())
    } else {
        Err(ProcessPolicyError::denied_with_fix(
            normalized,
            "not in allowed_commands",
            allow_fix(normalized, &policy.allowed_commands),
        ))
    }
}

fn matches_command(command: &str, pattern: &str) -> bool {
    matches_name(command, pattern)
        || matches_resolved(command, std::iter::once(pattern), &resolve_executable)
}

/// Same answer as [`matches_command`] on each pattern. Every name is compared
/// before any path is resolved: resolving searches all of `PATH`, which took
/// most of the time of a hook's Git call on Windows (0717).
fn matches_any(
    command: &str,
    patterns: &[String],
    resolve: &dyn Fn(&str) -> Option<PathBuf>,
) -> bool {
    patterns
        .iter()
        .any(|pattern| matches_name(command, pattern))
        || matches_resolved(command, patterns.iter().map(String::as_str), resolve)
}

fn matches_name(command: &str, pattern: &str) -> bool {
    let pattern = pattern.trim();
    let command = command.trim();

    if pattern.eq_ignore_ascii_case(command) {
        return true;
    }

    // Basename-only comparison (path components stripped) so allowlist entries
    // like "cargo" match "cargo.exe" and absolute resolved paths.
    let command_base = command_basename(command);
    let pattern_base = command_basename(pattern);
    !command_base.is_empty()
        && !pattern_base.is_empty()
        && command_base.eq_ignore_ascii_case(pattern_base)
}

/// True when the command and one of the patterns are the same file on disk.
fn matches_resolved<'a>(
    command: &str,
    mut patterns: impl Iterator<Item = &'a str>,
    resolve: &dyn Fn(&str) -> Option<PathBuf>,
) -> bool {
    let Some(first) = patterns.next() else {
        return false;
    };
    let Some(command_path) = resolve(command.trim()) else {
        return false;
    };
    std::iter::once(first)
        .chain(patterns)
        .any(|pattern| resolve(pattern.trim()).as_ref() == Some(&command_path))
}

/// Basename of a command path (handles `/` and `\` on all platforms).
pub fn command_basename(command: &str) -> &str {
    let trimmed = command.trim().trim_matches('"');
    trimmed
        .rsplit(['\\', '/'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed)
}

fn resolve_executable(name: &str) -> Option<PathBuf> {
    let path = std::path::Path::new(name);
    if path.is_absolute() || path.components().count() > 1 {
        return std::fs::canonicalize(path).ok();
    }

    crate::util::which::which(name).and_then(|p| std::fs::canonicalize(p).ok())
}

/// Merge a built-in allowlist with config allow/deny lists (extend-not-replace).
///
/// Effective allowlist = (`built_in` ∪ `extra_allowed`) − `denied`.
/// `strict` defaults to `true` when `config_strict` is `None`.
pub fn merge_process_policy(
    built_in: &[String],
    extra_allowed: &[String],
    denied: &[String],
    config_strict: Option<bool>,
    default_timeout_secs: u64,
) -> ProcessPolicy {
    let denied_set: BTreeSet<String> = denied
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let mut allowed: BTreeSet<String> = BTreeSet::new();
    for entry in built_in.iter().chain(extra_allowed.iter()) {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        if denied_set
            .iter()
            .any(|d| d.eq_ignore_ascii_case(trimmed) || matches_command(trimmed, d))
        {
            continue;
        }
        allowed.insert(trimmed.to_string());
    }

    ProcessPolicy {
        allowed_commands: allowed.into_iter().collect(),
        denied_commands: denied_set.into_iter().collect(),
        default_timeout_secs,
        strict: config_strict.unwrap_or(true),
    }
}

#[cfg(windows)]
pub fn force_unlock_processes(destination: &std::path::Path) -> Result<()> {
    windows_unlock::force_unlock(destination)
}

#[cfg(windows)]
mod windows_unlock {
    use miette::{IntoDiagnostic, Result, WrapErr, miette};
    use std::collections::BTreeSet;
    use std::ffi::OsString;
    use std::io;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    use windows_sys::Win32::Foundation::{FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
        QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
    };

    const WINDOWS_TO_UNIX_EPOCH_100NS: u64 = 116_444_736_000_000_000;
    const PEER_EXIT_BUDGET: Duration = Duration::from_secs(5);

    pub(super) fn force_unlock(destination: &Path) -> Result<()> {
        // SAFETY: The pseudo-handle refers to this process and requires no close.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let updater_image = image_path(unsafe { GetCurrentProcess() })
            .into_diagnostic()
            .wrap_err("Could not identify the running Ledgerful executable")?;
        if !destination.is_absolute()
            || std::fs::canonicalize(destination).ok()
                != Some(
                    std::fs::canonicalize(&updater_image)
                        .into_diagnostic()
                        .wrap_err("Could not resolve the running Ledgerful executable")?,
                )
        {
            return Err(miette!(
                "Force-unlock requires the absolute path of the running Ledgerful installation"
            ));
        }
        stop_install_peers(&updater_image)
    }

    fn updater_ancestry(system: &System, updater_pid: Pid) -> Option<BTreeSet<Pid>> {
        let mut next = system.process(updater_pid)?.parent();
        let mut protected = BTreeSet::from([updater_pid]);
        while let Some(pid) = next {
            // A recycled ancestor PID can lead to a cycle. Keeping all visited
            // PIDs protected errs on the side of leaving a process running.
            if !protected.insert(pid) {
                break;
            }
            next = system.process(pid).and_then(sysinfo::Process::parent);
        }
        Some(protected)
    }

    fn stop_install_peers(updater_image: &Path) -> Result<()> {
        let name = updater_image
            .file_name()
            .ok_or_else(|| miette!("Missing process image name"))?;
        let snapshot_start = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|time| u64::try_from(time.as_nanos() / 100).ok())
            .and_then(|ticks| ticks.checked_add(WINDOWS_TO_UNIX_EPOCH_100NS))
            .ok_or_else(|| miette!("Could not determine the Windows process snapshot time"))?;
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        let protected = updater_ancestry(&system, Pid::from_u32(std::process::id()))
            .ok_or_else(|| miette!("Process snapshot did not contain the running updater"))?;
        let mut candidates: Vec<_> = system
            .processes()
            .iter()
            .filter(|(pid, process)| {
                !protected.contains(*pid) && process.name().eq_ignore_ascii_case(name)
            })
            .map(|(pid, _)| pid.as_u32())
            .collect();
        candidates.sort_unstable();

        let deadline = Instant::now() + PEER_EXIT_BUDGET;
        for pid in candidates {
            let Some(peer) = open_verified_peer(pid, updater_image, snapshot_start) else {
                continue;
            };
            stop_peer(&peer, deadline)
                .into_diagnostic()
                .wrap_err_with(|| {
                    format!("Could not stop verified Ledgerful process {pid}. Close it and retry.")
                })?;
        }
        Ok(())
    }

    fn open_verified_peer(
        pid: u32,
        updater_image: &Path,
        snapshot_start: u64,
    ) -> Option<OwnedHandle> {
        // SAFETY: The returned handle is either null or owned by this call.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        if raw.is_null() {
            return None;
        }
        // SAFETY: Transfer ownership of the non-null process handle exactly once.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let process = unsafe { OwnedHandle::from_raw_handle(raw) };
        let created = creation_time(process.as_raw_handle()).ok()?;
        // Name and PID from the snapshot are only discovery hints. Validate
        // and stop through the same live handle, skipping new/recycled PIDs.
        if created >= snapshot_start
            || image_path(process.as_raw_handle()).ok()?.as_os_str() != updater_image.as_os_str()
        {
            return None;
        }
        Some(process)
    }

    fn image_path(process: HANDLE) -> io::Result<PathBuf> {
        let mut path = vec![0; 32768];
        let mut length = path.len() as u32;
        // SAFETY: The buffer is writable for the supplied UTF-16 length.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe {
            QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut length)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // Match this OS-reported image path exactly. Resolving the candidate's
        // links now could misidentify a running image if a link was retargeted.
        Ok(PathBuf::from(OsString::from_wide(&path[..length as usize])))
    }

    fn creation_time(process: HANDLE) -> io::Result<u64> {
        let mut created = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut exited, mut kernel, mut user) = (created, created, created);
        // SAFETY: All four outputs refer to separate writable FILETIME values.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    fn stop_peer(peer: &OwnedHandle, deadline: Instant) -> io::Result<()> {
        let process = peer.as_raw_handle();
        // SAFETY: The retained handle refers to the same process verified by
        // open_verified_peer and remains valid for the termination and waits.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            match WaitForSingleObject(process, 0) {
                WAIT_OBJECT_0 => return Ok(()),
                WAIT_TIMEOUT => {}
                _ => return Err(io::Error::last_os_error()),
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "process exit budget exhausted",
                ));
            }
            if TerminateProcess(process, 1) == 0 {
                let error = io::Error::last_os_error();
                // A peer may have exited on its own after the initial wait.
                return if WaitForSingleObject(process, 0) == WAIT_OBJECT_0 {
                    Ok(())
                } else {
                    Err(error)
                };
            }
            match WaitForSingleObject(process, remaining.as_millis() as u32) {
                WAIT_OBJECT_0 => Ok(()),
                WAIT_TIMEOUT => Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "process did not exit",
                )),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::process::{Child, Command, Stdio};

        struct FixtureProcess(Child);

        impl Drop for FixtureProcess {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        fn copy_waiting_process(directory: &Path) -> FixtureProcess {
            std::fs::create_dir(directory).unwrap();
            let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
            let executable = directory.join("ledgerful.exe");
            std::fs::copy(system.join("System32").join("cmd.exe"), &executable).unwrap();
            let child = Command::new(executable)
                .args(["/d", "/q", "/c", "set /p LEDGERFUL_FORCE_UNLOCK_TEST="])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            FixtureProcess(child)
        }

        #[test]
        fn windows_force_unlock_stops_only_the_exact_install() {
            let work = tempfile::tempdir().unwrap();
            let mut peer = copy_waiting_process(&work.path().join("same-install"));
            let mut unrelated = copy_waiting_process(&work.path().join("different-install"));
            let image = image_path(peer.0.as_raw_handle()).unwrap();
            let created = creation_time(peer.0.as_raw_handle()).unwrap();
            assert!(open_verified_peer(peer.0.id(), &image, created).is_none());

            stop_install_peers(&image).unwrap();

            assert!(peer.0.try_wait().unwrap().is_some());
            assert!(unrelated.0.try_wait().unwrap().is_none());
        }

        #[test]
        fn windows_force_unlock_refuses_a_different_destination() {
            let work = tempfile::tempdir().unwrap();
            let destination = work.path().join("ledgerful.exe");
            std::fs::write(&destination, b"other install").unwrap();
            let error = force_unlock(&destination).unwrap_err().to_string();
            assert!(error.contains("running Ledgerful installation"), "{error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[test]
    fn a_command_allowed_by_name_searches_no_path() {
        for command in [
            "git",
            "GIT.exe",
            "C:/Program Files/Git/cmd/git.exe",
            "cargo",
        ] {
            let searched = std::cell::Cell::new(0);
            let resolve = |_: &str| {
                searched.set(searched.get() + 1);
                None
            };
            assert!(check_policy_with(command, &ProcessPolicy::default(), &resolve).is_ok());
            assert_eq!(searched.get(), 0, "{command}");
        }
    }

    #[test]
    fn the_same_file_under_another_name_is_still_recognised() {
        let policy = |allowed: &[&str], denied: &[&str]| ProcessPolicy {
            allowed_commands: allowed.iter().map(ToString::to_string).collect(),
            denied_commands: denied.iter().map(ToString::to_string).collect(),
            ..ProcessPolicy::default()
        };
        let searched = std::cell::RefCell::new(Vec::new());
        let resolve = |name: &str| {
            searched.borrow_mut().push(name.to_string());
            match name {
                "alias" | "tool" => Some(PathBuf::from("/bin/tool")),
                "other" => Some(PathBuf::from("/bin/other")),
                _ => None,
            }
        };
        let check = |command: &str, policy: &ProcessPolicy| {
            check_policy_with(command, policy, &resolve).is_ok()
        };

        assert!(check("alias", &policy(&["other", "tool"], &[])));
        assert_eq!(
            searched.take(),
            ["alias", "other", "tool"],
            "the command itself is resolved once"
        );
        assert!(!check("alias", &policy(&["other"], &[])));
        // A denied file stays denied under a name that is on the allowlist.
        assert!(!check("alias", &policy(&["alias"], &["tool"])));
        assert!(check("alias", &policy(&["alias"], &["other"])));
        // Two names that are not on disk are not the same file.
        assert!(!check("absent", &policy(&["missing"], &[])));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_denied_program_is_denied() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("tool");
        let link = dir.path().join("harmless");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        std::os::unix::fs::symlink(&tool, &link).unwrap();
        let name = |path: &std::path::Path| path.to_str().unwrap().to_string();
        let mut policy = ProcessPolicy {
            allowed_commands: vec![name(&link)],
            ..ProcessPolicy::default()
        };
        assert!(check_policy(&name(&link), &policy).is_ok());
        policy.denied_commands = vec![name(&tool)];
        assert!(check_policy(&name(&link), &policy).is_err());
    }

    #[test]
    fn test_default_policy_is_strict_with_builtin_allowlist() {
        let policy = ProcessPolicy::default();
        assert!(policy.strict);
        assert!(!policy.allowed_commands.is_empty());
        assert!(check_policy("cargo", &policy).is_ok());
        assert!(check_policy("npm", &policy).is_ok());
        assert!(check_policy("pytest", &policy).is_ok());
        assert!(check_policy("git", &policy).is_ok());
        // Auto-policy generates bun/deno steps; must not break under default-strict.
        assert!(check_policy("bun", &policy).is_ok());
        assert!(check_policy("deno", &policy).is_ok());
        assert!(check_policy("bun.exe", &policy).is_ok());
        assert!(check_policy("deno.cmd", &policy).is_ok());
        assert!(check_policy("curl", &policy).is_err());
    }

    #[test]
    fn test_empty_allowlist_strict_refuses() {
        let policy = ProcessPolicy {
            allowed_commands: Vec::new(),
            denied_commands: Vec::new(),
            default_timeout_secs: 300,
            strict: true,
        };
        assert!(check_policy("cargo", &policy).is_err());
    }

    #[test]
    fn test_empty_allowlist_non_strict_allows() {
        let policy = ProcessPolicy {
            allowed_commands: Vec::new(),
            denied_commands: Vec::new(),
            default_timeout_secs: 300,
            strict: false,
        };
        assert!(check_policy("anything", &policy).is_ok());
    }

    #[test]
    fn test_deny_list_blocks_command() {
        let policy = ProcessPolicy {
            denied_commands: vec!["rm".to_string()],
            ..ProcessPolicy::default()
        };
        assert!(check_policy("rm", &policy).is_err());
    }

    #[test]
    fn test_allow_list_permits_only_allowed_commands() {
        let policy = ProcessPolicy {
            allowed_commands: vec!["cargo".to_string(), "cargo.exe".to_string()],
            denied_commands: Vec::new(),
            default_timeout_secs: 300,
            strict: true,
        };
        assert!(check_policy("cargo", &policy).is_ok());
        assert!(check_policy("npm", &policy).is_err());
    }

    #[test]
    fn test_canonical_path_matches_allowlisted_name() {
        let policy = ProcessPolicy {
            allowed_commands: vec!["cargo".to_string()],
            denied_commands: Vec::new(),
            default_timeout_secs: 300,
            strict: true,
        };
        let Some(cargo_path) = resolve_executable("cargo") else {
            // cargo not on PATH in this environment — skip path match
            return;
        };
        assert!(check_policy(cargo_path.to_string_lossy().as_ref(), &policy).is_ok());
    }

    #[test]
    fn denial_message_has_three_parts() {
        let err = check_policy(
            "curl",
            &ProcessPolicy {
                allowed_commands: vec!["cargo".to_string()],
                denied_commands: Vec::new(),
                default_timeout_secs: 300,
                strict: true,
            },
        )
        .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("curl"), "command: {text}");
        assert!(text.contains("not in allowed_commands"), "reason: {text}");
        assert!(
            text.ends_with("ledgerful config set \"verify.allowed_commands=['curl']\""),
            "fix: {text}"
        );
    }

    #[test]
    fn the_fix_keeps_the_users_own_entries() {
        let policy = merge_process_policy(
            &builtin_allowed_commands(),
            &["my-tool".to_string()],
            &["rm".to_string()],
            None,
            300,
        );
        let fix = |command: &str| {
            check_policy(command, &policy)
                .expect_err(command)
                .to_string()
        };
        assert!(
            fix("java").ends_with("\"verify.allowed_commands=['my-tool', 'java']\""),
            "{}",
            fix("java")
        );
        assert!(fix("rm").contains("remove it from `denied_commands`"));
        assert!(fix("it's").contains("add \"it's\" to `allowed_commands` below"));
    }

    #[rstest]
    #[case::extends_without_dropping_builtins(
        &["my-tool".to_string()] as &[String],
        &[] as &[String],
        None,
        true,  // cargo still allowed
        true   // my-tool allowed
    )]
    #[case::deny_overrides_builtin(
        &[] as &[String],
        &["cargo".to_string()] as &[String],
        None,
        false, // cargo denied
        false  // my-tool not present
    )]
    fn merge_extend_not_replace(
        #[case] extra: &[String],
        #[case] denied: &[String],
        #[case] strict: Option<bool>,
        #[case] cargo_ok: bool,
        #[case] my_tool_ok: bool,
    ) {
        let policy = merge_process_policy(&builtin_allowed_commands(), extra, denied, strict, 300);
        assert_eq!(
            check_policy("cargo", &policy).is_ok(),
            cargo_ok,
            "cargo policy mismatch"
        );
        if extra.iter().any(|s| s == "my-tool") {
            assert_eq!(
                check_policy("my-tool", &policy).is_ok(),
                my_tool_ok,
                "my-tool policy mismatch"
            );
        }
    }

    #[test]
    fn merge_strict_false_empty_allowlist_is_permissive_footgun() {
        // Documented footgun: empty built-in + no extras + strict=false
        // re-opens "allow anything" (deny list still wins if populated).
        let policy = merge_process_policy(&[], &[], &[], Some(false), 300);
        assert!(!policy.strict);
        assert!(policy.allowed_commands.is_empty());
        assert!(check_policy("curl", &policy).is_ok());
        assert!(check_policy("cargo", &policy).is_ok());
    }

    #[test]
    fn merge_deny_overrides_allow() {
        let policy = merge_process_policy(
            &builtin_allowed_commands(),
            &["curl".to_string()],
            &["curl".to_string()],
            Some(true),
            120,
        );
        assert!(check_policy("curl", &policy).is_err());
        assert!(check_policy("cargo", &policy).is_ok());
        assert_eq!(policy.default_timeout_secs, 120);
        assert!(policy.strict);
    }

    #[test]
    fn merge_strict_defaults_true() {
        let policy = merge_process_policy(&[], &[], &[], None, 300);
        assert!(policy.strict);
        assert!(check_policy("anything", &policy).is_err());
    }
}
