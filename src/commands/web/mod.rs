pub mod api;
pub mod auth;
pub mod error;
pub mod git_meta;
pub mod server;
pub mod spa_dir;
pub mod state;
pub mod types;

use crate::cli::args::{WebCommands, WebStartArgs};
use crate::commands::helpers::get_layout;
use crate::commands::pid::PidFile;
use crate::commands::web::auth::{generate_token, resolve_session_token};
use crate::commands::web::spa_dir::validate_spa_dir;
use crate::commands::web::state::{AppState, HANDOFF_TTL, HandoffCode};
use crate::state::layout::{Layout, StateDirOrigin, get_layout_with_state_origin};
use camino::{Utf8Path, Utf8PathBuf};
use miette::{IntoDiagnostic, Result, miette};
use owo_colors::{OwoColorize, Stream};
use std::collections::HashSet;
use std::io::Write;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Instant;

const TOKEN_ENV_VAR: &str = "LEDGERFUL_WEB_TOKEN";
/// Comma-separated peer IPs required when `--allow-public` binds non-loopback.
const PEER_ALLOWLIST_ENV: &str = "LEDGERFUL_WEB_PEER_ALLOWLIST";

/// Dispatch a `ledgerful web` subcommand.
pub fn execute_web(command: WebCommands) -> Result<()> {
    match command {
        WebCommands::Start(args) => start_web(args),
        WebCommands::Stop => {
            let layout = get_layout()?;
            crate::commands::pid::stop(&layout.web_pid_file())
        }
        WebCommands::Status { json } => print_web_status(json),
    }
}

fn start_web(args: WebStartArgs) -> Result<()> {
    let (layout, origin) = get_layout_with_state_origin()?;

    if !layout.state_dir.exists() {
        return Err(miette!(
            "Ledgerful state directory not found: {}. Run 'ledgerful init' first.",
            layout.state_dir
        ));
    }

    let pid_path = layout.web_pid_file();

    if let Some(pid) = PidFile::read(&pid_path)? {
        if PidFile::is_alive_and_ours(pid) {
            return Err(miette!(
                "Another ledgerful web server is already running (PID {}). Use 'ledgerful web stop' first.",
                pid
            ));
        }
        PidFile::remove(&pid_path);
    }

    validate_bind(&args.bind, args.allow_public)?;
    let peer_allowlist = resolve_peer_allowlist(args.allow_public, &args.bind)?;
    let spa_dir = match args.spa_dir.as_ref() {
        Some(dir) => Some(validate_spa_dir(dir)?),
        None => None,
    };

    let env_token = match std::env::var(TOKEN_ENV_VAR) {
        Ok(v) => Some(v),
        Err(std::env::VarError::NotPresent) => None,
        // Non-Unicode env is treated as an explicit empty supply → refuse.
        Err(std::env::VarError::NotUnicode(_)) => Some(String::new()),
    };
    let resolution = resolve_session_token(args.token.clone(), env_token)?;
    let token = resolution.into_token();
    let base_url = format!("http://{}:{}/", args.bind, args.port);

    let token_file_path = if !args.print_token {
        Some(write_session_token_file(&layout, &token)?)
    } else {
        None
    };

    if args.background {
        // Background path returns before --open; never mints a handoff code
        // (spec §2.7 — --background --open remains a no-op for browser open).
        return spawn_background_server(
            args,
            layout,
            origin,
            &base_url,
            &token,
            token_file_path.as_deref(),
        );
    }

    // Mint a single-use handoff code only for foreground --open (track 0090).
    let handoff = if args.open {
        Some(HandoffCode {
            code: generate_token(),
            expires_at: Instant::now() + HANDOFF_TTL,
        })
    } else {
        None
    };
    let handoff_code = handoff.as_ref().map(|h| h.code.clone());

    let _pid_guard = PidFile::create(pid_path)?;
    let state = Arc::new(
        AppState::new(layout, token.clone(), spa_dir, peer_allowlist, handoff)
            .with_change_evidence(origin, args.disable_change_evidence),
    );

    println!("Starting ledgerful web at {}", base_url);

    // Browser open is deferred until after the TCP listener is bound (see
    // `run_server_then_open`). Opening first races the accept loop: the first
    // navigation can fail or land without `#c=`, which leaves the SPA on Sign in.
    let open_url = if args.open {
        handoff_code
            .as_ref()
            .map(|code| format!("{base_url}#c={code}"))
    } else {
        None
    };

    if !args.open {
        emit_token_notice(&token, args.print_token, token_file_path.as_deref());
        println!(
            "Open {} in your browser and paste the auth token to sign in.",
            base_url
        );
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(crate::index::syntax_tree::STACK_BYTES)
        .enable_all()
        .build()
        .into_diagnostic()?;

    rt.block_on(run_server_then_open(
        args.bind,
        args.port,
        state,
        open_url,
        base_url.clone(),
    ))?;

    Ok(())
}

/// Format the operator-facing token notice. Pure so tests can assert
/// redaction without capturing process stdout.
///
/// Default is `print_token=false` (track 0090 W1): only the token-file path is
/// mentioned. Pass `--print-token=true` to include the hex token (opt-in
/// escape hatch for demos / CI). When false, the token value must never appear.
fn format_token_notice(token: &str, print_token: bool, token_file: Option<&Utf8Path>) -> String {
    if print_token {
        format!("Auth token: {token}")
    } else if let Some(path) = token_file {
        format!("Auth token written to {path}")
    } else {
        "Auth token suppressed (default); no token file path available.".to_string()
    }
}

/// Operator-facing message for the `--open` auto-sign-in path (never includes
/// the handoff code or session token).
fn format_open_notice(base_url: &str) -> String {
    format!("Opening {base_url} — signing in automatically.")
}

/// Print the token or only the file path (DoD-5).
fn emit_token_notice(token: &str, print_token: bool, token_file: Option<&Utf8Path>) {
    println!("{}", format_token_notice(token, print_token, token_file));
}

/// Write the session token to a user-only file under the state dir.
fn write_session_token_file(
    layout: &crate::state::layout::Layout,
    token: &str,
) -> Result<Utf8PathBuf> {
    layout.ensure_dir(&layout.state_dir)?;
    let path = layout.web_session_token_file();
    std::fs::write(path.as_std_path(), token.as_bytes())
        .map_err(|e| miette!("Failed to write session token file {}: {}", path, e))?;
    restrict_token_file_permissions(path.as_std_path())?;
    Ok(path)
}

/// Best-effort user-only permissions on the session token file.
///
/// Unix: `0600`. Windows: attempt a user-only DACL via `icacls`; if that fails,
/// document residual (file inherits directory ACL — same-user TCB; incidental
/// multi-user hardening is best-effort only).
fn restrict_token_file_permissions(path: &std::path::Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(path, perms)
            .map_err(|e| miette!("Failed to set 0600 on token file: {e}"))?;
    }
    #[cfg(windows)]
    {
        // Residual: full Windows ACL APIs are heavier than warranted for
        // incidental-leak defense. Prefer `icacls` to grant the current user
        // only; on failure we keep the file and warn (do not claim 0600).
        if let Ok(user) = std::env::var("USERNAME") {
            let path_str = path.to_string_lossy();
            let status = std::process::Command::new("icacls")
                .args([
                    path_str.as_ref(),
                    "/inheritance:r",
                    "/grant:r",
                    &format!("{user}:(R,W)"),
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            match status {
                Ok(s) if s.success() => {}
                _ => {
                    tracing::warn!(
                        "Could not tighten Windows ACL on session token file {}; \
                         file may inherit directory ACLs (same-user TCB residual)",
                        path.display()
                    );
                }
            }
        }
    }
    Ok(())
}

/// Resolve peer allowlist for public bind mode.
///
/// When `allow_public` is set and bind is non-loopback, require a non-empty
/// `LEDGERFUL_WEB_PEER_ALLOWLIST` of comma-separated IP addresses.
pub fn resolve_peer_allowlist(allow_public: bool, bind: &str) -> Result<Option<HashSet<IpAddr>>> {
    if !allow_public || is_loopback_bind(bind) {
        return Ok(None);
    }

    let raw = std::env::var(PEER_ALLOWLIST_ENV).map_err(|_| {
        miette!(
            "--allow-public with non-loopback bind requires {PEER_ALLOWLIST_ENV} \
             (comma-separated peer IPs). Example: set {PEER_ALLOWLIST_ENV}=203.0.113.10 \
             Public mode without an allowlist is refused (safe-by-default). \
             Fully-supported public Host/CORS rewrite is a future track."
        )
    })?;
    parse_peer_allowlist(&raw).map(Some)
}

/// Parse a comma-separated peer IP allowlist (pure; used by start + tests).
pub fn parse_peer_allowlist(raw: &str) -> Result<HashSet<IpAddr>> {
    let mut set = HashSet::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let ip: IpAddr = part.parse().map_err(|_| {
            miette!("Invalid IP in {PEER_ALLOWLIST_ENV}: '{part}'. Expected comma-separated IPs.")
        })?;
        set.insert(ip);
    }
    if set.is_empty() {
        return Err(miette!(
            "{PEER_ALLOWLIST_ENV} is empty. Provide at least one peer IP, or bind to loopback \
             without --allow-public."
        ));
    }
    Ok(set)
}

fn is_loopback_bind(bind: &str) -> bool {
    if bind == "127.0.0.1" || bind == "::1" || bind == "localhost" {
        return true;
    }
    if let Ok(addr) = bind.parse::<IpAddr>() {
        return addr.is_loopback();
    }
    false
}

#[cfg(unix)]
fn spawn_background_server(
    args: WebStartArgs,
    layout: Layout,
    origin: StateDirOrigin,
    url: &str,
    token: &str,
    token_file: Option<&Utf8Path>,
) -> Result<()> {
    println!("Starting ledgerful web in the background at {}", url);
    emit_token_notice(token, args.print_token, token_file);

    let pid_path = layout.web_pid_file();
    // Remove stale PID file so the child can create a fresh one.
    PidFile::remove(&pid_path);

    #[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
    crate::change_evidence::passive_startup::confirm_parent_before_background_fork();

    // Double-fork to detach the daemon. The current process exits; the final
    // child continues as the server.
    // Legitimate: Unix double-fork to daemonize the web server process.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    match unsafe { nix::unistd::fork() } {
        Ok(nix::unistd::ForkResult::Parent { .. }) => {
            // Parent exits immediately after the child is launched. The child
            // will write its own PID file once it starts.
            std::process::exit(0);
        }
        Ok(nix::unistd::ForkResult::Child) => {
            // Detach from controlling terminal and continue as the daemon.
            let _ = nix::unistd::setsid();
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            match unsafe { nix::unistd::fork() } {
                Ok(nix::unistd::ForkResult::Parent { .. }) => {
                    std::process::exit(0);
                }
                Ok(nix::unistd::ForkResult::Child) => {
                    #[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
                    if !args.disable_change_evidence {
                        // SAFETY: the native initializer also requires the
                        // executable's pre-thread background intent and a
                        // single-task final child. No SQLite is used here yet.
                        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                        let startup = unsafe {
                            crate::change_evidence::passive_startup::install_in_background_child()
                        };
                        if let Err(error) = startup {
                            eprintln!("{error}");
                            std::process::exit(1);
                        }
                    }
                    // SAFETY: single-threaded child process after double-fork,
                    // no other threads can observe the env mutation.
                    // Legitimate: pass auth token to daemonized child via env.
                    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                    unsafe {
                        std::env::set_var(TOKEN_ENV_VAR, token);
                    }
                    let _ = std::fs::write(pid_path.as_std_path(), std::process::id().to_string());
                    run_server_blocking(args, layout, origin);
                    std::process::exit(0);
                }
                Err(e) => {
                    eprintln!("Failed to daemonize: {}", e);
                    std::process::exit(1);
                }
            }
        }
        Err(e) => Err(miette!("Failed to fork background server: {}", e)),
    }
}

#[cfg(unix)]
fn run_server_blocking(args: WebStartArgs, layout: Layout, origin: StateDirOrigin) {
    let env_token = match std::env::var(TOKEN_ENV_VAR) {
        Ok(v) => Some(v),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => Some(String::new()),
    };
    let token = match resolve_session_token(args.token.clone(), env_token) {
        Ok(r) => r.into_token(),
        Err(e) => {
            eprintln!("{e:?}");
            return;
        }
    };
    let spa_dir = match args.spa_dir.as_ref() {
        Some(dir) => match validate_spa_dir(dir) {
            Ok(p) => Some(p),
            Err(e) => {
                eprintln!("{e:?}");
                return;
            }
        },
        None => None,
    };
    let peer_allowlist = match resolve_peer_allowlist(args.allow_public, &args.bind) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e:?}");
            return;
        }
    };
    // Background daemon path never mints a handoff code (no --open browser).
    let state = Arc::new(
        AppState::new(layout, token, spa_dir, peer_allowlist, None)
            .with_change_evidence(origin, args.disable_change_evidence),
    );
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(crate::index::syntax_tree::STACK_BYTES)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("Failed to build tokio runtime: {}", e);
            return;
        }
    };
    // No handoff open on the background path (spec §2.7).
    let base = format!("http://{}:{}/", args.bind, args.port);
    let _ = rt.block_on(run_server_then_open(
        args.bind, args.port, state, None, base,
    ));
}

#[cfg(target_os = "windows")]
fn spawn_background_server(
    args: WebStartArgs,
    layout: Layout,
    _origin: StateDirOrigin,
    url: &str,
    token: &str,
    token_file: Option<&Utf8Path>,
) -> Result<()> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    use windows_sys::Win32::System::Threading::DETACHED_PROCESS;

    println!("Starting ledgerful web in the background at {}", url);
    emit_token_notice(token, args.print_token, token_file);

    let pid_path = layout.web_pid_file();
    PidFile::remove(&pid_path);

    // Legitimate: Windows re-exec of this binary as a detached web daemon.
    // nosemgrep: rust.lang.security.current-exe.current-exe
    let current_exe = std::env::current_exe()
        .into_diagnostic()
        .map_err(|e| miette!("Failed to locate current executable: {}", e))?;
    let mut command = std::process::Command::new(current_exe);
    command.arg("web").arg("start");
    command.arg("--port").arg(args.port.to_string());
    command.arg("--bind").arg(&args.bind);
    if let Some(spa_dir) = args.spa_dir {
        command.arg("--spa-dir").arg(spa_dir.as_str());
    }
    if args.allow_public {
        command.arg("--allow-public");
    }
    if args.disable_change_evidence {
        command.arg("--disable-change-evidence");
    }
    // Do NOT pass --token on the process command line (track 0090 W2).
    // Command lines are enumerable without knowing where the token file lives
    // (Task Manager / Get-CimInstance / Sysmon process-create events) and
    // outlive the session in telemetry logs. LEDGERFUL_WEB_TOKEN alone is
    // sufficient: the child calls resolve_session_token(args.token /* None */,
    // env_token) and falls through to the env branch. The hidden --token CLI
    // flag itself remains for operators who supply it intentionally — only
    // this background spawn path stops using it.
    // Preserve print_token preference for the child (child will not re-print if false
    // and token already written by parent; still avoid double-print of the secret).
    if !args.print_token {
        command.arg("--print-token").arg("false");
    }
    command.env(TOKEN_ENV_VAR, token);
    command.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);

    let _child = command
        .spawn()
        .map_err(|e| miette!("Failed to spawn background server: {}", e))?;

    // The child process will create its own PID file once it starts. Do not
    // write it here; otherwise the child sees its own PID in the file and
    // thinks another server is already running.
    Ok(())
}

#[cfg(not(any(unix, target_os = "windows")))]
fn spawn_background_server(
    _args: WebStartArgs,
    _layout: Layout,
    _origin: StateDirOrigin,
    _url: &str,
    _token: &str,
    _token_file: Option<&Utf8Path>,
) -> Result<()> {
    Err(miette!("Background mode is not supported on this platform"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WebPidState {
    Running,
    StalePid,
    ReusedPid,
    NoPidFile,
}

impl WebPidState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::StalePid => "stalePid",
            Self::ReusedPid => "reusedPid",
            Self::NoPidFile => "noPidFile",
        }
    }

    fn next_command(self) -> &'static str {
        match self {
            Self::Running => "ledgerful web stop",
            Self::StalePid | Self::ReusedPid | Self::NoPidFile => "ledgerful web start",
        }
    }
}

fn classify_web_pid(pid: Option<u32>) -> WebPidState {
    match pid {
        None => WebPidState::NoPidFile,
        Some(pid) if PidFile::is_alive_and_ours(pid) => WebPidState::Running,
        Some(pid) if PidFile::is_alive(pid) => WebPidState::ReusedPid,
        Some(_) => WebPidState::StalePid,
    }
}

fn print_web_status(json: bool) -> Result<()> {
    let layout = get_layout()?;
    let pid_path = layout.web_pid_file();
    let pid = PidFile::read(&pid_path)?;
    let state = classify_web_pid(pid);
    let next = state.next_command();

    if json {
        let mut envelope = serde_json::json!({
            "schemaVersion": 1,
            "state": state.as_str(),
            "pidFile": pid_path.as_str(),
            "next": next,
        });
        if let Some(pid) = pid
            && let Some(obj) = envelope.as_object_mut()
        {
            obj.insert("pid".into(), serde_json::json!(pid));
        }
        let mut stdout = std::io::stdout().lock();
        serde_json::to_writer(&mut stdout, &envelope).into_diagnostic()?;
        stdout.write_all(b"\n").into_diagnostic()?;
        return Ok(());
    }

    match (state, pid) {
        (WebPidState::Running, Some(pid)) => {
            println!("ledgerful web is running (PID {pid})");
        }
        (WebPidState::StalePid, Some(pid)) => {
            println!("ledgerful web is not running (stale PID {pid} in {pid_path})");
        }
        (WebPidState::ReusedPid, Some(pid)) => {
            println!("ledgerful web is not running (reused PID {pid} in {pid_path})");
        }
        _ => {
            println!("ledgerful web is not running (no PID file at {pid_path})");
        }
    }
    println!("Next: {next}");
    Ok(())
}

/// Bind first, then open the browser (if requested), then serve forever.
///
/// Order matters for `--open` handoff: the SPA must load after the listener is
/// accepting, with the `#c=` fragment intact, so `POST /api/session/exchange`
/// can run before the operator ever pastes a token.
async fn run_server_then_open(
    bind: String,
    port: u16,
    state: Arc<AppState>,
    open_url: Option<String>,
    base_url: String,
) -> Result<()> {
    use std::net::SocketAddr;
    use tokio::net::TcpListener;

    let addr = SocketAddr::new(
        bind.parse()
            .map_err(|e| miette!("Invalid bind address {bind}: {e}"))?,
        port,
    );
    let listener = TcpListener::bind(addr).await.into_diagnostic()?;
    let bound = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| addr.to_string());
    // 0154: product bind notice must survive default WARN floor (not tracing INFO).
    println!("ledgerful web listening on {bound}");

    if let Some(url) = open_url.as_deref() {
        // Never print the `#c=` form (scrollback would defeat single-use handoff).
        println!("{}", format_open_notice(&base_url));
        if let Err(e) = open_browser_for_handoff(url) {
            tracing::warn!("Failed to open browser for handoff: {e}");
        }
    }

    let router = server::router(state.clone());
    server::serve_listener(listener, router, state, None).await
}

/// Open a URL that may contain a `#fragment` without letting the Windows shell
/// treat `#` as a cmd comment (which strips the handoff code).
///
/// When `LEDGERFUL_WEB_OPEN_URL_FILE` is set, write the URL there instead of
/// launching a browser (integration / Playwright harness only).
fn open_browser_for_handoff(url: &str) -> Result<(), String> {
    if let Ok(path) = std::env::var("LEDGERFUL_WEB_OPEN_URL_FILE") {
        std::fs::write(&path, url).map_err(|e| format!("write open-url file {path}: {e}"))?;
        return Ok(());
    }
    #[cfg(windows)]
    {
        open_browser_windows_shell_execute(url)
    }
    #[cfg(not(windows))]
    {
        webbrowser::open(url).map_err(|e| e.to_string())
    }
}

#[cfg(windows)]
fn open_browser_windows_shell_execute(url: &str) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut core::ffi::c_void,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    // ShellExecuteW("open", url) preserves URL fragments; `cmd /c start`
    // treats `#…` as a batch comment and drops the handoff code.
    let op = wide("open");
    let file = wide(url);
    // > 32 means success per ShellExecute docs.
    // Legitimate: Win32 ShellExecuteW is the supported way to open a browser with a
    // fragment-bearing URL; no untrusted input reaches the command line.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let rc = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            ptr::null(),
            ptr::null(),
            1, // SW_SHOWNORMAL
        )
    };
    if rc as usize <= 32 {
        return Err(format!("ShellExecuteW failed with code {rc}"));
    }
    Ok(())
}

fn validate_bind(bind: &str, allow_public: bool) -> Result<()> {
    if is_loopback_bind(bind) {
        return Ok(());
    }

    if allow_public {
        print_public_warning(bind);
        return Ok(());
    }

    Err(miette!(
        "Server must bind to a loopback address unless --allow-public is set. Got: {}",
        bind
    ))
}

fn print_public_warning(bind: &str) {
    let msg = format!(
        "WARNING: binding ledgerful web to non-loopback address {}",
        bind
    );
    let line: String = msg.chars().map(|_| '=').collect();

    eprintln!("{}", line.if_supports_color(Stream::Stderr, |s| s.red()));
    eprintln!("{}", msg.if_supports_color(Stream::Stderr, |s| s.red()));
    eprintln!(
        "{}",
        "This exposes the dashboard to anyone who can reach the bind address."
            .if_supports_color(Stream::Stderr, |s| s.red())
    );
    eprintln!(
        "{}",
        format!(
            "Require {PEER_ALLOWLIST_ENV} (peer IPs). Host validation is a rebinding defense only, not a network ACL."
        ).if_supports_color(Stream::Stderr, |s| s.red())

    );
    eprintln!(
        "{}",
        "Prefer LEDGERFUL_WEB_TOKEN / the session token file over shell history."
            .if_supports_color(Stream::Stderr, |s| s.red())
    );
    eprintln!("{}", line.if_supports_color(Stream::Stderr, |s| s.red()));
}

#[cfg(test)]
mod tests {
    use super::*;

    mod env_guard {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/integration/common/env_guard.rs"
        ));
    }
    use env_guard::TempEnv;

    #[test]
    fn peer_allowlist_required_for_public_non_loopback() {
        // Pure parse tests — env-dependent refuse is covered by parse emptiness.
        let err = parse_peer_allowlist("").unwrap_err();
        let msg = format!("{err:?}");
        assert!(msg.contains("empty") || msg.contains("PEER"), "{msg}");
    }

    #[test]
    fn peer_allowlist_parses_ips() {
        let set = parse_peer_allowlist("203.0.113.10, 2001:db8::1").unwrap();
        assert!(set.contains(&"203.0.113.10".parse().unwrap()));
        assert!(set.contains(&"2001:db8::1".parse().unwrap()));
    }

    #[test]
    fn peer_allowlist_rejects_garbage() {
        let err = parse_peer_allowlist("not-an-ip").unwrap_err();
        let msg = format!("{err:?}");
        assert!(msg.contains("Invalid") || msg.contains("IP"), "{msg}");
    }

    #[test]
    fn loopback_bind_detection() {
        assert!(is_loopback_bind("127.0.0.1"));
        assert!(is_loopback_bind("::1"));
        assert!(is_loopback_bind("localhost"));
        assert!(!is_loopback_bind("0.0.0.0"));
        assert!(!is_loopback_bind("192.168.1.1"));
    }

    #[test]
    #[serial_test::serial(env)]
    fn public_non_loopback_without_allowlist_refuses() {
        // Isolate process env so a developer/CI LEDGERFUL_WEB_PEER_ALLOWLIST
        // cannot turn this refuse path into a false pass.
        let _clear = TempEnv::remove(PEER_ALLOWLIST_ENV);
        // Combined with DoD-1 (blank token refuse), the 0.0.0.0 + Host:127.0.0.1
        // + blank-token footgun is closed: public bind needs allowlist, blank
        // token never starts.
        assert!(
            resolve_peer_allowlist(true, "0.0.0.0").is_err(),
            "public bind without allowlist env must refuse"
        );
        assert!(resolve_peer_allowlist(false, "0.0.0.0").is_ok());
        assert!(resolve_peer_allowlist(true, "127.0.0.1").is_ok());
    }

    #[test]
    #[serial_test::serial(env)]
    fn public_non_loopback_with_allowlist_accepts() {
        let _set = TempEnv::set(PEER_ALLOWLIST_ENV, "203.0.113.10");
        let set = resolve_peer_allowlist(true, "0.0.0.0").unwrap();
        let set = set.expect("allowlist present");
        assert!(set.contains(&"203.0.113.10".parse().unwrap()));
    }

    #[test]
    fn write_session_token_file_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let layout =
            crate::state::layout::Layout::new(camino::Utf8Path::from_path(tmp.path()).unwrap());
        std::fs::create_dir_all(layout.state_dir.as_std_path()).unwrap();
        let token = "a".repeat(64);
        let path = write_session_token_file(&layout, &token).unwrap();
        assert!(path.as_str().ends_with("web-session-token"));
        let read = std::fs::read_to_string(path.as_std_path()).unwrap();
        assert_eq!(read, token);
    }

    #[test]
    fn format_token_notice_print_true_includes_token() {
        let token = "a".repeat(64);
        let notice = format_token_notice(&token, true, None);
        assert!(
            notice.contains(&token),
            "--print-token=true (opt-in) must show token"
        );
        assert!(notice.starts_with("Auth token:"));
    }

    #[test]
    fn format_token_notice_print_false_redacts_token_and_shows_path() {
        let token = "b".repeat(64);
        let path = Utf8Path::new("/tmp/.ledgerful/web-session-token");
        let notice = format_token_notice(&token, false, Some(path));
        assert!(
            !notice.contains(&token),
            "default print_token=false must not include the token value: {notice}"
        );
        assert!(
            notice.contains("web-session-token"),
            "default must report the file path: {notice}"
        );
        assert!(notice.contains("Auth token written to"));
    }

    #[test]
    fn format_token_notice_print_false_without_path_still_redacts() {
        let token = "c".repeat(64);
        let notice = format_token_notice(&token, false, None);
        assert!(!notice.contains(&token));
        assert!(!notice.contains("Auth token: c"));
    }

    #[test]
    fn format_open_notice_never_includes_handoff_or_token() {
        let base = "http://127.0.0.1:52001/";
        let notice = format_open_notice(base);
        assert!(notice.contains(base));
        assert!(notice.contains("signing in automatically"));
        assert!(
            !notice.contains("#c="),
            "open notice must never print the fragment code: {notice}"
        );
        assert!(!notice.contains("Auth token:"));
    }

    #[test]
    fn open_url_format_uses_fragment_not_query() {
        // Pure format check for the browser-open URL (never printed to stdout).
        let base = "http://127.0.0.1:52001/";
        let code = "a".repeat(64);
        let open_url = format!("{base}#c={code}");
        assert!(open_url.starts_with(base));
        assert!(open_url.contains("#c="));
        assert!(!open_url.contains("?"));
        assert!(!open_url.contains("&c="));
    }

    #[test]
    fn open_before_listen_is_not_the_start_order() {
        // start_web must open the browser only after bind (run_server_then_open),
        // never webbrowser::open before the runtime block_on.
        let src = include_str!("mod.rs");
        assert!(
            src.contains("run_server_then_open"),
            "start_web must open the browser only after bind via run_server_then_open"
        );
        let start_web = src
            .split("fn start_web")
            .nth(1)
            .and_then(|s| s.split("fn format_token_notice").next())
            .expect("start_web body");
        assert!(
            !start_web.contains("webbrowser::open"),
            "start_web must not call webbrowser::open before the server listens"
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_session_token_file_sets_0600() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let layout =
            crate::state::layout::Layout::new(camino::Utf8Path::from_path(tmp.path()).unwrap());
        std::fs::create_dir_all(layout.state_dir.as_std_path()).unwrap();
        let path = write_session_token_file(&layout, &"d".repeat(64)).unwrap();
        let mode = std::fs::metadata(path.as_std_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "Unix token file must be user-only 0600");
    }

    #[test]
    #[serial_test::serial(env)]
    fn combined_footgun_blank_token_and_public_both_refuse() {
        // DoD-1 + DoD-3: neither blank token nor public-without-allowlist starts.
        let _clear = TempEnv::remove(PEER_ALLOWLIST_ENV);
        assert!(resolve_session_token(Some(String::new()), None).is_err());
        assert!(resolve_session_token(None, Some(String::new())).is_err());
        assert!(resolve_peer_allowlist(true, "0.0.0.0").is_err());
    }

    #[test]
    fn classify_web_pid_running_is_this_process() {
        let pid = std::process::id();
        assert_eq!(classify_web_pid(Some(pid)), WebPidState::Running);
        assert_eq!(WebPidState::Running.next_command(), "ledgerful web stop");
    }

    #[test]
    fn classify_web_pid_missing_and_stale() {
        assert_eq!(classify_web_pid(None), WebPidState::NoPidFile);
        assert_eq!(WebPidState::NoPidFile.next_command(), "ledgerful web start");
        // A PID that cannot be alive on this host.
        assert_eq!(classify_web_pid(Some(u32::MAX)), WebPidState::StalePid);
        assert_eq!(WebPidState::StalePid.next_command(), "ledgerful web start");
        assert_eq!(WebPidState::ReusedPid.next_command(), "ledgerful web start");
    }

    #[test]
    fn status_read_path_does_not_remove_pid_file() {
        let src = include_str!("mod.rs");
        let status_fn = src.split("fn print_web_status").nth(1).unwrap_or("");
        let status_fn = status_fn.split("#[cfg(test)]").next().unwrap_or(status_fn);
        assert!(
            !status_fn.contains("PidFile::remove"),
            "print_web_status must not remove the PID file"
        );
        assert!(
            !status_fn.contains("fs::remove_file"),
            "print_web_status must not fs::remove_file"
        );
        assert!(
            !status_fn.contains("start_web"),
            "print_web_status must not start the server"
        );
    }
}
