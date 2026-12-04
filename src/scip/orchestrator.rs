//! SCIP toolchain detection and generation.
//!
//! Detection is a **capability probe** (base exe + `--version`), not a PATH
//! lookup. A rustup shim that exits non-zero is reported unavailable (0095).

use crate::platform::process_policy::{ProcessPolicy, check_policy};
use miette::{IntoDiagnostic, Result, miette};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tracing::info;

const SCIP_INDEX_TIMEOUT_SECS: u64 = 600;
/// Short timeout for capability probes (`exe --version`).
const SCIP_PROBE_TIMEOUT_SECS: u64 = 5;

/// Process-wide cache: exe name → resolved `PathBuf` after a successful
/// `--version` probe (`None` = probed, not capable).
fn capability_cache() -> &'static Mutex<HashMap<String, Option<PathBuf>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<PathBuf>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(test)]
static RUSTUP_WHICH_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Clear the capability cache (tests only).
#[cfg(test)]
pub fn clear_capability_cache_for_test() {
    if let Ok(mut guard) = capability_cache().lock() {
        guard.clear();
    }
    probe_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    RUSTUP_WHICH_CALLS.store(0, std::sync::atomic::Ordering::SeqCst);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScipToolchain {
    RustAnalyzer,
    ScipTypescript,
    ScipPython,
}

pub(crate) const SCIP_TOOLCHAINS: [ScipToolchain; 3] = [
    ScipToolchain::RustAnalyzer,
    ScipToolchain::ScipTypescript,
    ScipToolchain::ScipPython,
];

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionMode {
    Imported,
    Automatic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionStatus {
    MissingRootMarker,
    PolicyDenied,
    Unavailable,
    Selected,
    NotProbedAfterSelection,
}

impl SelectionStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::MissingRootMarker => "missing_root_marker",
            Self::PolicyDenied => "policy_denied",
            Self::Unavailable => "unavailable",
            Self::Selected => "selected",
            Self::NotProbedAfterSelection => "not_probed_after_selection",
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SelectionRow {
    pub toolchain: &'static str,
    pub root_markers: Vec<&'static str>,
    pub status: SelectionStatus,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ScipSelection {
    pub mode: SelectionMode,
    pub selected_toolchain: Option<&'static str>,
    pub rows: Vec<SelectionRow>,
}

impl ScipSelection {
    pub(crate) fn imported() -> Self {
        Self {
            mode: SelectionMode::Imported,
            selected_toolchain: None,
            rows: Vec::new(),
        }
    }
}

pub(crate) fn select_auto(
    root: &Path,
    policy: &ProcessPolicy,
) -> (ScipSelection, Option<(ScipToolchain, PathBuf)>) {
    select_auto_with(root, |tool| resolve_for_selection(tool, policy))
}

fn select_auto_with(
    root: &Path,
    mut probe: impl FnMut(ScipToolchain) -> Result<PathBuf, SelectionStatus>,
) -> (ScipSelection, Option<(ScipToolchain, PathBuf)>) {
    let mut selected = None;
    let rows = SCIP_TOOLCHAINS
        .into_iter()
        .map(|tool| {
            let (root_markers, marker_error) = tool.root_markers(root);
            let status = if root_markers.is_empty() {
                if marker_error {
                    SelectionStatus::Unavailable
                } else {
                    SelectionStatus::MissingRootMarker
                }
            } else if selected.is_some() {
                SelectionStatus::NotProbedAfterSelection
            } else {
                match probe(tool) {
                    Ok(path) => {
                        selected = Some((tool, path));
                        SelectionStatus::Selected
                    }
                    Err(status) => status,
                }
            };
            SelectionRow {
                toolchain: tool.exe_name(),
                root_markers,
                status,
            }
        })
        .collect();
    let selection = ScipSelection {
        mode: SelectionMode::Automatic,
        selected_toolchain: selected.as_ref().map(|(tool, _)| tool.exe_name()),
        rows,
    };
    (selection, selected)
}

fn resolve_for_selection(
    tool: ScipToolchain,
    policy: &ProcessPolicy,
) -> Result<PathBuf, SelectionStatus> {
    resolve_for_selection_with(
        tool,
        policy,
        crate::util::which::which,
        probe_version_at,
        rustup_which_at,
    )
}

fn resolve_for_selection_with(
    tool: ScipToolchain,
    policy: &ProcessPolicy,
    mut which: impl FnMut(&str) -> Option<PathBuf>,
    mut probe: impl FnMut(&Path) -> bool,
    mut rustup: impl FnMut(&Path, &str) -> Option<PathBuf>,
) -> Result<PathBuf, SelectionStatus> {
    let denied = |_| SelectionStatus::PolicyDenied;
    let logical = tool.exe_name();
    check_policy(logical, policy).map_err(denied)?;
    if let Some(path) = which(logical) {
        check_selected_executable(logical, &path, policy).map_err(denied)?;
        if probe(&path) {
            return Ok(path);
        }
    }
    if tool != ScipToolchain::RustAnalyzer {
        return Err(SelectionStatus::Unavailable);
    }
    check_policy("rustup", policy).map_err(denied)?;
    let rustup_path = which("rustup").ok_or(SelectionStatus::Unavailable)?;
    check_selected_executable("rustup", &rustup_path, policy).map_err(denied)?;
    let path = rustup(&rustup_path, logical)
        .filter(|path| path.is_absolute())
        .ok_or(SelectionStatus::Unavailable)?;
    check_selected_executable(logical, &path, policy).map_err(denied)?;
    if probe(&path) {
        Ok(path)
    } else {
        Err(SelectionStatus::Unavailable)
    }
}

fn check_selected_executable(
    logical: &str,
    path: &Path,
    policy: &ProcessPolicy,
) -> Result<(), crate::platform::process_policy::ProcessPolicyError> {
    use crate::platform::process_policy::ProcessPolicyError;
    check_policy(logical, policy)?;
    let spelling = path
        .to_str()
        .filter(|_| path.is_absolute())
        .ok_or_else(|| ProcessPolicyError::denied(logical, "unverifiable resolved executable"))?;
    check_policy(spelling, policy)
}

impl ScipToolchain {
    pub fn language_label(self) -> &'static str {
        match self {
            Self::RustAnalyzer => "Rust",
            Self::ScipTypescript => "TypeScript",
            Self::ScipPython => "Python",
        }
    }

    pub fn exe_name(self) -> &'static str {
        match self {
            Self::RustAnalyzer => "rust-analyzer",
            Self::ScipTypescript => "scip-typescript",
            Self::ScipPython => "scip-python",
        }
    }

    pub(crate) fn marker_names(self) -> &'static [&'static str] {
        match self {
            Self::RustAnalyzer => &["Cargo.toml"],
            Self::ScipTypescript => &["package.json", "tsconfig.json"],
            Self::ScipPython => &["pyproject.toml", "requirements.txt"],
        }
    }

    pub(crate) fn root_markers(self, root: &Path) -> (Vec<&'static str>, bool) {
        let mut found = Vec::new();
        let mut error = false;
        for &name in self.marker_names() {
            match std::fs::symlink_metadata(root.join(name)) {
                Ok(meta) if meta.is_file() => found.push(name),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => error = true,
            }
        }
        (found, error)
    }

    pub fn install_hint(self) -> &'static str {
        match self {
            Self::RustAnalyzer => "rustup component add rust-analyzer",
            Self::ScipTypescript => "npm install -g @sourcegraph/scip-typescript",
            Self::ScipPython => "npm install -g @sourcegraph/scip-python",
        }
    }

    /// Return **all** available toolchains for this repo, ordered by language
    /// priority (Rust → TypeScript → Python). Used by `doctor`.
    ///
    /// `--auto-scip` generation still runs only the first entry (same priority);
    /// multi-language generation in one run is out of scope for 0095.
    pub fn detect_all(repo_root: &Path) -> Vec<Self> {
        SCIP_TOOLCHAINS
            .into_iter()
            .filter(|tool| {
                tool.marker_names()
                    .iter()
                    .any(|marker| repo_root.join(marker).exists())
                    && is_capable(tool.exe_name())
            })
            .collect()
    }

    /// First available toolchain by language priority (for `--auto-scip` generate).
    pub fn detect(repo_root: &Path) -> Option<Self> {
        Self::detect_all(repo_root).into_iter().next()
    }

    /// Probe every known SCIP base executable (regardless of repo markers).
    /// Used by `doctor` for per-language availability lines.
    pub fn probe_all_languages() -> Vec<(Self, bool)> {
        SCIP_TOOLCHAINS
            .into_iter()
            .map(|t| (t, is_capable(t.exe_name())))
            .collect()
    }

    /// Generate a SCIP index. Uses the **configured** process policy (DoD-12).
    pub fn generate(&self, repo_root: &Path, policy: &ProcessPolicy) -> Result<PathBuf> {
        let exe = self.exe_name();
        check_policy(exe, policy).into_diagnostic()?;
        let resolved = resolve_for_selection(*self, policy).map_err(|status| {
            miette!(
                "SCIP indexer '{}': {}. Setup help: `{}`.",
                exe,
                status.as_str(),
                self.install_hint()
            )
        })?;
        self.generate_at(repo_root, policy, &resolved)
    }

    pub(crate) fn generate_at(
        &self,
        repo_root: &Path,
        policy: &ProcessPolicy,
        resolved: &Path,
    ) -> Result<PathBuf> {
        check_selected_executable(self.exe_name(), resolved, policy).into_diagnostic()?;
        let temp_filename = "ledgerful.temp.scip";
        let output_path = repo_root.join(temp_filename);
        let exe_args = match self {
            Self::RustAnalyzer => vec!["scip", ".", "--output", temp_filename],
            Self::ScipTypescript => vec!["index", "--output", temp_filename],
            Self::ScipPython => {
                let project_name = repo_root
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("ledgerful-project");
                vec![
                    "index",
                    ".",
                    "--project-name",
                    project_name,
                    "--output",
                    temp_filename,
                ]
            }
        };

        let mut cmd = Command::new(resolved);
        cmd.args(exe_args);
        cmd.current_dir(repo_root);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        info!("Running SCIP indexer: {:?}", cmd);

        let mut child = cmd.spawn().into_diagnostic()?;

        // Drain stdout/stderr in background threads to prevent pipe-buffer
        // deadlock. rust-analyzer scip emits thousands of warning lines on
        // stderr; if the OS pipe buffer (~64 KB on Windows) fills and nobody
        // is reading, the child blocks on write() and appears to "hang" —
        // causing a false timeout. Drain continuously and capture the tail
        // for error reporting.
        let stderr_handle = child.stderr.take();
        let stdout_handle = child.stdout.take();
        let stderr_thread = std::thread::spawn(move || {
            let mut buf = Vec::with_capacity(8192);
            if let Some(mut r) = stderr_handle {
                let mut chunk = [0u8; 4096];
                loop {
                    use std::io::Read;
                    match r.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if buf.len() > 8192 {
                                buf.drain(0..buf.len() - 8192);
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
            buf
        });
        let stdout_thread = std::thread::spawn(move || {
            let mut buf = Vec::with_capacity(8192);
            if let Some(mut r) = stdout_handle {
                let mut chunk = [0u8; 4096];
                loop {
                    use std::io::Read;
                    match r.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if buf.len() > 8192 {
                                buf.drain(0..buf.len() - 8192);
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
            buf
        });

        let timeout = Duration::from_secs(SCIP_INDEX_TIMEOUT_SECS);
        let wait_result = wait_timeout::ChildExt::wait_timeout(&mut child, timeout);
        let status = match wait_result {
            Ok(Some(status)) => status,
            Ok(None) => {
                let _ = child.kill();
                let _ = stderr_thread.join();
                let _ = stdout_thread.join();
                return Err(miette!(
                    "SCIP indexer timed out after {} seconds",
                    SCIP_INDEX_TIMEOUT_SECS
                ));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = stderr_thread.join();
                let _ = stdout_thread.join();
                return Err(miette!("Failed to wait for SCIP indexer: {}", e));
            }
        };

        let stderr_buf = stderr_thread.join().unwrap_or_default();
        let _stdout_buf = stdout_thread.join().unwrap_or_default();

        if !status.success() {
            let stderr = String::from_utf8_lossy(&stderr_buf).to_string();
            return Err(miette!(
                "SCIP indexer failed with status: {}: {}",
                status,
                stderr
            ));
        }

        if !output_path.exists() {
            return Err(miette!(
                "SCIP indexer succeeded but {} was not generated",
                temp_filename
            ));
        }

        Ok(output_path)
    }
}

/// Capability probe: run **base executable** + `--version` under a short timeout.
///
/// Never probes the composite ingestion command (`rust-analyzer scip --version`
/// is invalid). Exit 0 → available; anything else → not available.
///
/// Results are cached per process as the resolved `PathBuf` after `--version`.
pub fn is_capable(binary: &str) -> bool {
    resolve_scip_binary(binary).is_some()
}

/// Resolve a SCIP indexer executable.
///
/// `rust-analyzer` is resolved through `rustup which` first, so the rustup shim
/// on PATH is never invoked (invoking it can fan out into a chain of ~10 MB shim
/// processes). Other toolchains, and rust-analyzer on a non-rustup install, fall
/// back to PATH plus the `--version` probe.
///
/// Cached after the first `--version` probe so `rustup which` / `probe_version_at`
/// run at most once per binary per process.
pub(crate) fn resolve_scip_binary(binary: &str) -> Option<PathBuf> {
    resolve_scip_binary_with(capability_cache(), binary, resolve_scip_binary_uncached)
}

/// Cache-then-probe with the lock held, factored so a test can supply a probe.
fn resolve_scip_binary_with(
    cache: &std::sync::Mutex<std::collections::HashMap<String, Option<PathBuf>>>,
    binary: &str,
    probe: impl FnOnce(&str) -> Option<PathBuf>,
) -> Option<PathBuf> {
    // A poisoned cache is recovered rather than disabling caching for the rest
    // of the process; the map itself is never left half-written.
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(cached) = guard.get(binary) {
        return cached.clone();
    }
    // Resolve while holding the lock. A check-then-act cache lets every
    // concurrent caller run its own `--version` probe before any of them fills
    // the cache. `doctor` currently probes serially, so this is defensive for
    // parallel callers rather than the cause of any observed probe count.
    let resolved = probe(binary);
    guard.insert(binary.to_string(), resolved.clone());
    resolved
}

fn resolve_scip_binary_uncached(binary: &str) -> Option<PathBuf> {
    resolve_scip_binary_uncached_with(
        binary,
        crate::util::which::which,
        rustup_which,
        probe_version_at,
    )
}

/// Resolution policy, with the lookups injected so the ordering is testable.
fn resolve_scip_binary_uncached_with(
    binary: &str,
    which: impl Fn(&str) -> Option<PathBuf>,
    rustup: impl Fn(&str) -> Option<PathBuf>,
    probe: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let base = binary
        .strip_suffix(".exe")
        .or_else(|| binary.strip_suffix(".EXE"))
        .unwrap_or(binary);

    if base.eq_ignore_ascii_case("rust-analyzer") {
        // Ask rustup for the real tool first. The PATH entry for rust-analyzer is
        // usually the rustup shim, and on some runners invoking that shim fans
        // out into a dozen-plus chained shim processes (each ~10 MB), which the
        // RSS sampler then counts. Probing the real binary avoids invoking it.
        if let Some(resolved) = rustup("rust-analyzer") {
            if !resolved.is_file() {
                return None;
            }
            return probe(&resolved).then_some(resolved);
        }
        // No rustup answer. If this is a rustup install, the PATH entry is the
        // shim and must not be invoked; report unavailable instead.
        let candidate = which(binary)?;
        if is_rustup_shim(&candidate) {
            return None;
        }
        return probe(&candidate).then_some(candidate);
    }

    let candidate = which(binary)?;
    probe(&candidate).then_some(candidate)
}

/// Whether `exe` *is* a rustup shim rather than a standalone tool that merely
/// shares a directory with `rustup`.
///
/// Co-location is not enough: Nix, Arch, Scoop, asdf and shared `bin/`
/// directories install a real `rust-analyzer` next to `rustup`, and skipping
/// those would regress setups that work today. A shim is the same file as
/// `rustup` (hardlink/symlink: same device+inode on Unix, byte-identical copy of
/// `rustup.exe` on Windows), so identity is compared instead.
fn is_rustup_shim(exe: &Path) -> bool {
    let Some(dir) = exe.parent() else {
        return false;
    };
    // Scoop (and mise on Windows) place a `<tool>.shim` descriptor beside every
    // launcher, and all those launchers are copies of one generic shim binary.
    // They are not rustup shims, so never treat them as such.
    if exe.with_extension("shim").is_file() {
        return false;
    }

    #[cfg(windows)]
    let names = ["rustup.exe", "rustup"];
    #[cfg(not(windows))]
    let names = ["rustup", "rustup.exe"];
    let Some(rustup) = names
        .iter()
        .map(|name| dir.join(name))
        .find(|candidate| candidate.is_file())
    else {
        return false;
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (Ok(candidate), Ok(rustup_meta)) = (std::fs::metadata(exe), std::fs::metadata(&rustup))
        else {
            return false;
        };
        if candidate.dev() != rustup_meta.dev() || candidate.ino() != rustup_meta.ino() {
            return false;
        }
        // A multiplexer (mise) symlinks several tools at one binary; only rustup
        // itself counts as the shim source.
        std::fs::canonicalize(&rustup)
            .ok()
            .and_then(|path| {
                path.file_name()
                    .map(|n| n.to_string_lossy().starts_with("rustup"))
            })
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        // rustup ships its Windows shims as byte copies of rustup.exe; compare
        // contents, not just length, so an equal-sized unrelated binary is not
        // mistaken for a shim.
        same_file_bytes(exe, &rustup)
    }
}

/// Byte-for-byte comparison, used only on platforms without inode identity.
#[cfg(not(unix))]
fn same_file_bytes(a: &Path, b: &Path) -> bool {
    use std::io::Read;

    let (Ok(mut left), Ok(mut right)) = (std::fs::File::open(a), std::fs::File::open(b)) else {
        return false;
    };
    let (Ok(left_meta), Ok(right_meta)) = (left.metadata(), right.metadata()) else {
        return false;
    };
    if left_meta.len() != right_meta.len() {
        return false;
    }
    let mut left_buf = [0_u8; 8192];
    let mut right_buf = [0_u8; 8192];
    loop {
        let left_read = match left.read(&mut left_buf) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        };
        if left_read == 0 {
            // Same length was checked, but a share can still return short reads,
            // so confirm EOF on the other side rather than assume it.
            let mut probe = [0_u8; 1];
            return matches!(right.read(&mut probe), Ok(0));
        }
        if right.read_exact(&mut right_buf[..left_read]).is_err() {
            return false;
        }
        if left_buf[..left_read] != right_buf[..left_read] {
            return false;
        }
    }
}

/// Parse `rustup which <component>` stdout (first non-empty trimmed line).
pub(crate) fn parse_rustup_which_stdout(stdout: &str) -> Option<PathBuf> {
    let line = stdout.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(PathBuf::from(line))
}

fn rustup_which(component: &str) -> Option<PathBuf> {
    #[cfg(test)]
    {
        RUSTUP_WHICH_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    rustup_which_at(Path::new("rustup"), component)
}

fn rustup_which_at(executable: &Path, component: &str) -> Option<PathBuf> {
    use process_wrap::std::CommandWrap;

    let mut cmd = Command::new(executable);
    cmd.args(["which", component])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut wrapped = CommandWrap::from(cmd);
    #[cfg(unix)]
    {
        use process_wrap::std::ProcessGroup;
        wrapped.wrap(ProcessGroup::leader());
    }
    #[cfg(windows)]
    {
        use process_wrap::std::JobObject;
        wrapped.wrap(JobObject);
    }
    let mut child = match wrapped.spawn() {
        Ok(child) => child,
        Err(_) => return None,
    };
    let stdout_handle = child.stdout().take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_handle {
            use std::io::Read;
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });

    let timeout = Duration::from_secs(SCIP_PROBE_TIMEOUT_SECS);
    let waited = {
        // SAFETY: just spawned and not consumed; the borrow ends with this block.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        match unsafe { child.try_inner_child_mut() } {
            Some(native) => wait_timeout::ChildExt::wait_timeout(native, timeout)
                .ok()
                .flatten(),
            None => None,
        }
    };
    let Some(status) = waited else {
        // Kill the whole group/job (a rustup descendant may hold the stdout pipe)
        // and reap it, then join the reader: with the group dead the pipe closes.
        let _ = child.start_kill();
        let _ = child.wait();
        let _ = reader.join();
        return None;
    };
    if !status.success() {
        // The output is discarded; kill any surviving group/job first so the
        // reader's pipe cannot stay open, then join it.
        let _ = child.start_kill();
        let _ = child.wait();
        let _ = reader.join();
        return None;
    }
    let stdout = reader.join().unwrap_or_default();
    let text = String::from_utf8_lossy(&stdout);
    parse_rustup_which_stdout(&text).filter(|p| p.is_file())
}

/// Process-wide cache of `--version` probe results, keyed by executable path.
///
/// `capability_cache` memoizes the *resolved* binary by name, but a caller that
/// reaches the probe with a concrete path would otherwise spawn it again. On the
/// hosted runner `doctor` was observed starting a dozen-plus
/// `rust-analyzer --version` probes inside one run (~10 MB each, all counted as
/// resident memory). This makes "one probe per executable per process" explicit.
fn probe_cache() -> &'static Mutex<HashMap<PathBuf, bool>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn probe_version_at(exe: &Path) -> bool {
    probe_version_once(probe_cache(), exe, run_version_probe)
}

/// Probe `exe` at most once per process.
///
/// The probe runs while the lock is held: concurrent callers wait for the first
/// result instead of each spawning their own `--version`.
fn probe_version_once(
    cache: &Mutex<HashMap<PathBuf, bool>>,
    exe: &Path,
    run: impl FnOnce(&Path) -> bool,
) -> bool {
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(cached) = guard.get(exe) {
        return *cached;
    }
    let available = run(exe);
    guard.insert(exe.to_path_buf(), available);
    available
}

/// Run `<exe> --version` inside a process group / Job Object.
///
/// A rustup shim starts the real tool as its child; the previous implementation
/// killed only the shim on timeout, which is how ~10 MB probe processes could be
/// left behind and then counted by the RSS sampler. The grouped spawn kills the
/// whole tree.
fn run_version_probe(exe: &Path) -> bool {
    use process_wrap::std::CommandWrap;

    let mut cmd = Command::new(exe);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut wrapped = CommandWrap::from(cmd);
    #[cfg(unix)]
    {
        use process_wrap::std::ProcessGroup;
        wrapped.wrap(ProcessGroup::leader());
    }
    #[cfg(windows)]
    {
        use process_wrap::std::JobObject;
        wrapped.wrap(JobObject);
    }

    let mut child = match wrapped.spawn() {
        Ok(child) => child,
        Err(_) => return false,
    };

    // Wait on the native child only. This deliberately does not go through
    // `spawn_wait_grouped`: that path spends its full reap grace (~2 s) after a
    // fast success on Unix, which would stall every probe while holding the
    // cache lock.
    let timeout = Duration::from_secs(SCIP_PROBE_TIMEOUT_SECS);
    let waited = {
        // SAFETY: just spawned and not consumed; the borrow ends with this block.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        match unsafe { child.try_inner_child_mut() } {
            Some(native) => wait_timeout::ChildExt::wait_timeout(native, timeout)
                .ok()
                .flatten(),
            None => None,
        }
    };
    match waited {
        Some(status) => status.success(),
        None => {
            // Kill the whole group/job so a rustup shim cannot leave the real
            // tool running, then reap it.
            let _ = child.start_kill();
            let _ = child.wait();
            false
        }
    }
}

/// Inject a capability result for tests (bypasses real spawn).
#[cfg(test)]
pub fn set_capability_for_test(binary: &str, available: bool) {
    let path = available.then(|| PathBuf::from(format!("__ledgerful_test_capable__/{binary}")));
    set_resolved_path_for_test(binary, path);
}

/// Inject a resolved SCIP path (tests only).
#[cfg(test)]
pub fn set_resolved_path_for_test(binary: &str, path: Option<PathBuf>) {
    if let Ok(mut guard) = capability_cache().lock() {
        guard.insert(binary.to_string(), path);
    }
}

#[cfg(test)]
fn rustup_which_call_count() -> usize {
    RUSTUP_WHICH_CALLS.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::process_policy::ProcessPolicy;

    #[test]
    #[serial_test::serial(scip_capability_cache)]
    fn detect_all_empty_repo_returns_empty() {
        clear_capability_cache_for_test();
        set_capability_for_test("rust-analyzer", false);
        set_capability_for_test("scip-typescript", false);
        set_capability_for_test("scip-python", false);
        let tmp = tempfile::tempdir().unwrap();
        assert!(ScipToolchain::detect_all(tmp.path()).is_empty());
    }

    #[test]
    #[serial_test::serial(scip_capability_cache)]
    fn detect_all_respects_capability_not_just_manifest() {
        clear_capability_cache_for_test();
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "[package]\nname=\"t\"\n").unwrap();
        set_capability_for_test("rust-analyzer", false);
        assert!(ScipToolchain::detect_all(tmp.path()).is_empty());
        set_capability_for_test("rust-analyzer", true);
        let found = ScipToolchain::detect_all(tmp.path());
        assert_eq!(found, vec![ScipToolchain::RustAnalyzer]);
    }

    #[test]
    fn generate_denied_by_process_policy() {
        let policy = ProcessPolicy {
            allowed_commands: vec!["cargo".to_string()],
            denied_commands: vec!["rust-analyzer".to_string()],
            default_timeout_secs: 30,
            strict: true,
        };
        let tmp = tempfile::tempdir().unwrap();
        let err = ScipToolchain::RustAnalyzer
            .generate(tmp.path(), &policy)
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("denied") || msg.contains("policy") || msg.contains("rust-analyzer"),
            "expected policy denial, got: {msg}"
        );
    }

    #[test]
    fn generate_not_on_allowlist_refused() {
        let policy = ProcessPolicy {
            allowed_commands: vec!["cargo".to_string()],
            denied_commands: Vec::new(),
            default_timeout_secs: 30,
            strict: true,
        };
        let tmp = tempfile::tempdir().unwrap();
        let err = ScipToolchain::RustAnalyzer
            .generate(tmp.path(), &policy)
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("allowed") || msg.contains("denied") || msg.contains("rust-analyzer"),
            "expected allowlist refusal, got: {msg}"
        );
    }

    #[test]
    #[serial_test::serial(scip_capability_cache)]
    fn capability_cache_returns_injected_value() {
        clear_capability_cache_for_test();
        set_capability_for_test("totally-fake-scip-tool-0095", false);
        assert!(!is_capable("totally-fake-scip-tool-0095"));
        set_capability_for_test("totally-fake-scip-tool-0095", true);
        assert!(is_capable("totally-fake-scip-tool-0095"));
    }

    #[test]
    fn parse_rustup_which_stdout_takes_first_nonempty_line() {
        let p = parse_rustup_which_stdout(
            "\n  C:\\Users\\me\\.rustup\\toolchains\\stable-x86_64-pc-windows-msvc\\bin\\rust-analyzer.exe  \n",
        )
        .expect("path");
        // Path::ends_with is component-based; Windows rustup output is one
        // component on Unix because `\` is not a separator.
        let displayed = p.to_string_lossy();
        assert!(
            displayed.ends_with("rust-analyzer.exe"),
            "unexpected parse: {displayed}"
        );
    }

    #[test]
    fn parse_rustup_which_stdout_empty_is_none() {
        assert!(parse_rustup_which_stdout("   \n\n").is_none());
    }

    #[test]
    #[serial_test::serial(scip_capability_cache)]
    fn resolve_rust_analyzer_via_rustup_when_component_installed() {
        clear_capability_cache_for_test();
        if rustup_which("rust-analyzer").is_none() {
            return;
        }
        let resolved = resolve_scip_binary("rust-analyzer")
            .expect("rustup which should resolve rust-analyzer");
        assert!(
            resolved.is_file(),
            "resolved rust-analyzer missing: {}",
            resolved.display()
        );
        assert!(
            is_capable("rust-analyzer"),
            "capability probe must succeed via rustup which when component is installed"
        );
    }

    #[test]
    #[allow(non_snake_case)] // project test naming: feature__condition__expected
    #[serial_test::serial(scip_capability_cache)]
    fn scip_resolve_path_cache__second_call__reuses_pathbuf_no_rustup() {
        clear_capability_cache_for_test();
        let injected = PathBuf::from("C:\\injected\\rust-analyzer.exe");
        set_resolved_path_for_test("rust-analyzer", Some(injected.clone()));
        let rustup_before = rustup_which_call_count();
        let first = resolve_scip_binary("rust-analyzer");
        let second = resolve_scip_binary("rust-analyzer");
        let rustup_after = rustup_which_call_count();
        assert_eq!(first.as_ref(), Some(&injected));
        assert_eq!(second, first, "second resolve must reuse cached PathBuf");
        assert_eq!(
            rustup_before, rustup_after,
            "second resolve must not invoke rustup which"
        );
    }

    #[test]
    fn scip_python_install_hint_is_npm_not_pip() {
        let hint = ScipToolchain::ScipPython.install_hint();
        assert!(
            hint.contains("npm") && hint.contains("@sourcegraph/scip-python"),
            "scip-python must advertise npm package, got: {hint}"
        );
        assert!(
            !hint.contains("pip"),
            "scip-python is not on PyPI; install_hint must not say pip: {hint}"
        );
    }
    #[test]
    fn scip_selection_stops_probing_after_first_permitted_candidate() {
        let tmp = tempfile::tempdir().unwrap();
        for marker in ["Cargo.toml", "tsconfig.json", "requirements.txt"] {
            std::fs::write(tmp.path().join(marker), "").unwrap();
        }
        let typescript = tmp.path().join(if cfg!(windows) {
            "scip-typescript.exe"
        } else {
            "scip-typescript"
        });
        let mut attempts = Vec::new();
        let (report, selected) = select_auto_with(tmp.path(), |tool| {
            attempts.push(tool);
            match tool {
                ScipToolchain::RustAnalyzer => Err(SelectionStatus::PolicyDenied),
                ScipToolchain::ScipTypescript => Ok(typescript.clone()),
                ScipToolchain::ScipPython => panic!("later candidate must not be probed"),
            }
        });
        assert_eq!(
            attempts,
            [ScipToolchain::RustAnalyzer, ScipToolchain::ScipTypescript]
        );
        assert_eq!(selected, Some((ScipToolchain::ScipTypescript, typescript)));
        assert_eq!(
            serde_json::to_value(report).unwrap(),
            serde_json::json!({
                "mode":"automatic","selected_toolchain":"scip-typescript",
                "rows":[
                    {"toolchain":"rust-analyzer","root_markers":["Cargo.toml"],"status":"policy_denied"},
                    {"toolchain":"scip-typescript","root_markers":["tsconfig.json"],"status":"selected"},
                    {"toolchain":"scip-python","root_markers":["requirements.txt"],"status":"not_probed_after_selection"}
                ]
            })
        );
    }

    #[test]
    fn scip_selection_missing_marker_precedes_unprobed() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "").unwrap();
        let (report, _) = select_auto_with(tmp.path(), |tool| {
            assert_eq!(tool, ScipToolchain::RustAnalyzer);
            Ok(tmp.path().join(tool.exe_name()))
        });
        assert_eq!(report.rows[1].status, SelectionStatus::MissingRootMarker);
        assert_eq!(report.rows[2].status, SelectionStatus::MissingRootMarker);
    }

    #[rstest::rstest]
    #[case(false, false, false, 1, 0, SelectionStatus::PolicyDenied)]
    #[case(false, true, false, 0, 0, SelectionStatus::PolicyDenied)]
    #[case(true, false, true, 2, 1, SelectionStatus::Selected)]
    #[case(true, false, false, 2, 1, SelectionStatus::Unavailable)]
    fn scip_selection_checks_fallback_and_primary_before_spawn(
        #[case] allow_rustup: bool,
        #[case] deny_primary: bool,
        #[case] fallback_works: bool,
        #[case] expected_probes: usize,
        #[case] expected_rustup: usize,
        #[case] expected_status: SelectionStatus,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let primary = root.join("rust-analyzer");
        let fallback = root.join("component").join("rust-analyzer");
        let launcher = root.join("rustup");
        let mut policy = ProcessPolicy::default();
        if allow_rustup {
            policy.allowed_commands.push("rustup".into());
        }
        if deny_primary {
            policy.denied_commands.push("rust-analyzer".into());
        }
        let mut probes = Vec::new();
        let mut launches = 0;
        let result = resolve_for_selection_with(
            ScipToolchain::RustAnalyzer,
            &policy,
            |name| Some(root.join(name)),
            |path| {
                probes.push(path.to_owned());
                path == fallback && fallback_works
            },
            |path, logical| {
                assert_eq!(path, launcher);
                assert_eq!(logical, "rust-analyzer");
                launches += 1;
                Some(fallback.clone())
            },
        );
        match result {
            Ok(path) => {
                assert_eq!(expected_status, SelectionStatus::Selected);
                assert_eq!(path, fallback);
            }
            Err(status) => assert_eq!(status, expected_status),
        }
        assert_eq!(launches, expected_rustup);
        assert_eq!(probes.len(), expected_probes);
        if expected_probes > 0 {
            assert_eq!(probes[0], primary);
        }
        if expected_probes > 1 {
            assert_eq!(probes[1], fallback);
        }
    }
    #[test]
    fn scip_selection_refuses_denied_fallback_executable_before_probe() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let launcher = root.join("rustup");
        let mut policy = ProcessPolicy::default();
        policy.allowed_commands.push("rustup".into());
        policy.denied_commands.push("blocked-rust-analyzer".into());
        let mut probes = Vec::new();
        let result = resolve_for_selection_with(
            ScipToolchain::RustAnalyzer,
            &policy,
            |name| Some(root.join(name)),
            |path| {
                probes.push(path.to_owned());
                false
            },
            |path, logical| {
                assert_eq!(path, launcher);
                assert_eq!(logical, "rust-analyzer");
                Some(root.join("blocked-rust-analyzer"))
            },
        );
        assert_eq!(result, Err(SelectionStatus::PolicyDenied));
        assert_eq!(probes, [root.join("rust-analyzer")]);
    }

    #[test]
    #[allow(non_snake_case)] // project test naming: feature__condition__expected
    fn resolve_scip_binary_with__concurrent_callers__probe_once() {
        use std::collections::HashMap;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier, Mutex};

        let cache: Arc<Mutex<HashMap<String, Option<PathBuf>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(2));

        let handles = (0..2)
            .map(|_| {
                let cache = Arc::clone(&cache);
                let calls = Arc::clone(&calls);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    resolve_scip_binary_with(&cache, "rust-analyzer", |_| {
                        calls.fetch_add(1, Ordering::SeqCst);
                        // Long enough that a check-then-act caller reaches the
                        // probe while the first one is still inside it.
                        std::thread::sleep(std::time::Duration::from_millis(150));
                        Some(PathBuf::from("rust-analyzer"))
                    })
                })
            })
            .collect::<Vec<_>>();

        for handle in handles {
            assert!(handle.join().expect("thread").is_some());
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "concurrent callers must share a single probe"
        );
    }

    #[test]
    #[allow(non_snake_case)]
    fn probe_version_once__concurrent_callers__probe_once() {
        use std::collections::HashMap;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier, Mutex};

        let cache: Arc<Mutex<HashMap<PathBuf, bool>>> = Arc::new(Mutex::new(HashMap::new()));
        let runs = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(2));
        let exe = PathBuf::from("rust-analyzer");

        let handles = (0..2)
            .map(|_| {
                let cache = Arc::clone(&cache);
                let runs = Arc::clone(&runs);
                let barrier = Arc::clone(&barrier);
                let exe = exe.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    probe_version_once(&cache, &exe, |_| {
                        runs.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(std::time::Duration::from_millis(150));
                        true
                    })
                })
            })
            .collect::<Vec<_>>();

        for handle in handles {
            assert!(handle.join().expect("thread"));
        }
        assert_eq!(
            runs.load(Ordering::SeqCst),
            1,
            "a probe must run once per executable per process"
        );
    }

    #[test]
    #[allow(non_snake_case)]
    fn probe_version_once__repeat_call__uses_the_cached_result() {
        use std::collections::HashMap;
        use std::path::PathBuf;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let cache = Mutex::new(HashMap::new());
        let runs = AtomicUsize::new(0);

        let capable = PathBuf::from("scip-tool");
        assert!(probe_version_once(&cache, &capable, |_| {
            runs.fetch_add(1, Ordering::SeqCst);
            true
        }));
        assert!(probe_version_once(&cache, &capable, |_| {
            panic!("probe must not run twice")
        }));
        assert_eq!(runs.load(Ordering::SeqCst), 1, "exactly one probe");

        // Negative results are cached too, so a broken shim is not re-probed.
        let broken = PathBuf::from("broken-scip-tool");
        assert!(!probe_version_once(&cache, &broken, |_| false));
        assert!(!probe_version_once(&cache, &broken, |_| {
            panic!("a failed probe must be cached as well")
        }));
    }

    #[cfg(unix)]
    #[test]
    #[allow(non_snake_case)]
    fn run_version_probe__fast_tool__returns_without_the_reap_grace() {
        // `/bin/true --version` exits immediately. The probe must not sit in a
        // post-success reap loop (that was a ~2 s stall per probe on Unix).
        let started = std::time::Instant::now();
        // `true` from PATH: `/bin/true` does not exist on macOS.
        assert!(run_version_probe(std::path::Path::new("true")));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "a fast probe must not wait for a reap grace: {:?}",
            started.elapsed()
        );
    }

    fn touch(path: &std::path::Path) {
        std::fs::write(path, b"").expect("touch");
    }

    #[test]
    #[allow(non_snake_case)]
    fn resolve_rust_analyzer__rustup_answers__never_consults_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let real = dir.path().join("rust-analyzer");
        touch(&real);

        let resolved = resolve_scip_binary_uncached_with(
            "rust-analyzer",
            |_| panic!("PATH must not be consulted when rustup answers"),
            |_| Some(real.clone()),
            |_| true,
        );
        assert_eq!(resolved, Some(real));
    }

    #[test]
    #[allow(non_snake_case)]
    fn resolve_rust_analyzer__no_rustup_and_shim_in_path__reports_unavailable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rustup = dir.path().join("rustup.exe");
        std::fs::write(&rustup, b"rustup-binary").expect("rustup");
        // A shim is the same file as rustup: hardlink it, which works on NTFS
        // and Unix and makes the identity check (inode / size) true.
        let shim = dir.path().join("rust-analyzer.exe");
        std::fs::hard_link(&rustup, &shim).expect("hardlink shim");

        let resolved = resolve_scip_binary_uncached_with(
            "rust-analyzer",
            |_| Some(shim.clone()),
            |_| None,
            |_| panic!("the rustup shim must never be probed"),
        );
        assert_eq!(resolved, None);
    }

    #[test]
    #[allow(non_snake_case)]
    fn is_rustup_shim__scoop_style_launcher__is_not_a_rustup_shim() {
        // Scoop installs a `<tool>.shim` beside a generic launcher binary that is
        // identical for every tool; that must not be read as a rustup shim.
        let dir = tempfile::tempdir().expect("tempdir");
        let launcher = b"generic-shim-launcher";
        std::fs::write(dir.path().join("rustup.exe"), launcher).expect("rustup.exe");
        let tool = dir.path().join("rust-analyzer.exe");
        std::fs::write(&tool, launcher).expect("rust-analyzer.exe");
        std::fs::write(dir.path().join("rust-analyzer.shim"), b"path = true\n").expect("shim");

        assert!(
            !is_rustup_shim(&tool),
            "a Scoop shim launcher must not be treated as a rustup shim"
        );

        let resolved = resolve_scip_binary_uncached_with(
            "rust-analyzer",
            |_| Some(tool.clone()),
            |_| None,
            |_| true,
        );
        assert_eq!(resolved, Some(tool));
    }

    #[test]
    #[allow(non_snake_case)]
    fn resolve_rust_analyzer__standalone_beside_rustup__still_probed() {
        // Nix / Arch / Scoop / asdf install a real rust-analyzer next to rustup;
        // co-location alone must not make it look like a shim.
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("rustup"), b"rustup-binary").expect("rustup");
        let tool = dir.path().join("rust-analyzer");
        std::fs::write(&tool, b"a much larger standalone rust-analyzer binary")
            .expect("standalone tool");

        let resolved = resolve_scip_binary_uncached_with(
            "rust-analyzer",
            |_| Some(tool.clone()),
            |_| None,
            |_| true,
        );
        assert_eq!(resolved, Some(tool));
    }

    #[test]
    #[allow(non_snake_case)]
    fn resolve_rust_analyzer__no_rustup_and_no_sibling__probes_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = dir.path().join("rust-analyzer");
        touch(&tool);

        let resolved = resolve_scip_binary_uncached_with(
            "rust-analyzer",
            |_| Some(tool.clone()),
            |_| None,
            |_| true,
        );
        assert_eq!(resolved, Some(tool));
    }

    #[test]
    #[allow(non_snake_case)]
    fn resolve_other_toolchain__probes_path_and_ignores_rustup() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = dir.path().join("scip-typescript");
        touch(&tool);
        touch(&dir.path().join("rustup"));

        let resolved = resolve_scip_binary_uncached_with(
            "scip-typescript",
            |_| Some(tool.clone()),
            |_| panic!("rustup is only consulted for rust-analyzer"),
            |_| true,
        );
        assert_eq!(resolved, Some(tool));
    }
}
