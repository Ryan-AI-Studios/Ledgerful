//! Provider credentials and the repository-root `.env` (track 0614 D1).
//!
//! A `.env` file is read only at the root of the discovered git work tree
//! (so a subdirectory and `-C` agree), only when it is a regular file that is
//! untracked and ignored by git, and only for the four provider API keys in
//! [`DOTENV_PROVIDER_KEYS`]. Model URLs and every other setting come from the
//! process environment or `.ledgerful/config.toml`, never from `.env`; a
//! `.env` that sets one gets a names-only warning.
//!
//! The file is opened without following links and every check runs on the
//! opened handle, so the bytes read are the bytes checked. Any check error
//! means no dotenv (fail closed). Contents are never printed or logged.
//!
//! Dedicated endpoint keys (`LEDGERFUL_OPENROUTER_ENDPOINT_KEY`,
//! `LEDGERFUL_OLLAMA_CLOUD_ENDPOINT_KEY`) are read from the process
//! environment only and are paired with the exact origin of the process-env
//! provider URL (`OPENROUTER_BASE_URL` / `OLLAMA_CLOUD_URL`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use super::ask::Provider;

/// The only names a repository `.env` may supply.
pub(crate) const DOTENV_PROVIDER_KEYS: [&str; 4] = [
    "GEMINI_API_KEY",
    "OLLAMA_CLOUD_API_KEY",
    "OLLAMA_API_KEY",
    "OPENROUTER_API_KEY",
];

/// Known non-key settings that a repository `.env` may no longer supply.
/// Named (never valued) in the migration warning.
pub(crate) const DOTENV_IGNORED_SETTINGS: [&str; 16] = [
    "LEDGERFUL_LOCAL_MODEL_URL",
    "LEDGERFUL_LOCAL_GENERATION_URL",
    "LEDGERFUL_LOCAL_EMBEDDING_URL",
    "OLLAMA_CLOUD_URL",
    "OPENROUTER_BASE_URL",
    "OLLAMA_CLOUD_MODEL",
    "OPENROUTER_MODEL",
    "LEDGERFUL_EMBEDDING_MODEL",
    "LEDGERFUL_GENERATION_MODEL",
    "LEDGERFUL_RERANK_MODEL",
    "LEDGERFUL_EMBEDDING_DIMENSIONS",
    "LEDGERFUL_LOCAL_CONTEXT_WINDOW",
    "LEDGERFUL_DISABLE_HNSW",
    ALLOWED_ORIGINS_ENV,
    OPENROUTER_ENDPOINT_KEY_ENV,
    OLLAMA_CLOUD_ENDPOINT_KEY_ENV,
];

/// Host allowlist for credential-free requests to other origins.
pub(crate) const ALLOWED_ORIGINS_ENV: &str = "LEDGERFUL_MODEL_ALLOWED_ORIGINS";
/// Dedicated OpenRouter-compatible gateway key (paired with `OPENROUTER_BASE_URL`).
pub(crate) const OPENROUTER_ENDPOINT_KEY_ENV: &str = "LEDGERFUL_OPENROUTER_ENDPOINT_KEY";
/// Dedicated Ollama-compatible gateway key (paired with `OLLAMA_CLOUD_URL`).
pub(crate) const OLLAMA_CLOUD_ENDPOINT_KEY_ENV: &str = "LEDGERFUL_OLLAMA_CLOUD_ENDPOINT_KEY";

/// Process-env URL variables. Their origins are host-named destinations.
pub(crate) const PROCESS_URL_VARS: [&str; 5] = [
    "LEDGERFUL_LOCAL_MODEL_URL",
    "LEDGERFUL_LOCAL_GENERATION_URL",
    "LEDGERFUL_LOCAL_EMBEDDING_URL",
    "OLLAMA_CLOUD_URL",
    "OPENROUTER_BASE_URL",
];

/// Largest `.env` read (bytes); a larger file is refused.
const MAX_DOTENV_BYTES: u64 = 64 * 1024;

/// Why a repository-root `.env` was not used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DotenvRefusal {
    /// A link, reparse point, directory or other non-regular file.
    NotRegularFile,
    /// Tracked by git (any letter case).
    Tracked,
    /// Not ignored by git.
    NotIgnored,
    /// Larger than 64 KiB.
    TooLarge,
    /// The file or the git checks could not be read.
    CheckFailed,
}

impl DotenvRefusal {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            DotenvRefusal::NotRegularFile => "it is not a regular file",
            DotenvRefusal::Tracked => "it is tracked by git",
            DotenvRefusal::NotIgnored => "it is not ignored by git",
            DotenvRefusal::TooLarge => "it is larger than 64 KiB",
            DotenvRefusal::CheckFailed => "it could not be checked",
        }
    }
}

/// Result of loading one repository-root `.env`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DotenvLoad {
    /// Provider keys only (first non-empty value of each name wins).
    pub keys: HashMap<String, String>,
    /// Known non-key settings present in the file (names only, sorted).
    pub ignored: Vec<String>,
    /// Set when a `.env` exists at the root but was refused.
    pub refusal: Option<DotenvRefusal>,
}

/// Where a provider key came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeySource {
    Config,
    ProcessEnv,
    Dotenv,
}

/// A provider key and its source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedKey {
    pub value: String,
    pub source: KeySource,
}

/// A dedicated endpoint key and the one origin it may be sent to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PairedKey {
    pub value: String,
    pub paired_origin: url::Origin,
}

type EnvReader = Box<dyn Fn(&str) -> Option<String>>;

/// Resolves provider keys (config → process env → repository-root `.env`)
/// and dedicated endpoint keys (process env only).
pub(crate) struct CredentialResolver {
    root: Option<PathBuf>,
    env: EnvReader,
    dotenv: std::cell::OnceCell<Arc<DotenvLoad>>,
}

impl CredentialResolver {
    /// The process environment and the `.env` at the root of the git work
    /// tree containing the current directory (none outside a work tree).
    pub(crate) fn from_process() -> Self {
        let root = std::env::current_dir().ok().and_then(|cwd| {
            let root = repo_root(&cwd);
            warn_about_non_root_dotenv(&cwd, root.as_deref());
            root
        });
        Self::for_root(root, Box::new(|name| std::env::var(name).ok()))
    }

    /// An explicit work tree root (`None` = no dotenv) and environment reader.
    pub(crate) fn for_root(root: Option<PathBuf>, env: EnvReader) -> Self {
        Self {
            root,
            env,
            dotenv: std::cell::OnceCell::new(),
        }
    }

    fn env_value(&self, name: &str) -> Option<String> {
        (self.env)(name)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    fn dotenv(&self) -> Arc<DotenvLoad> {
        Arc::clone(self.dotenv.get_or_init(|| match &self.root {
            Some(root) => cached_root_dotenv(root),
            None => Arc::new(DotenvLoad::default()),
        }))
    }

    /// One provider key by name: process env, then the root `.env`. Names
    /// outside [`DOTENV_PROVIDER_KEYS`] never come from the `.env`.
    pub(crate) fn key(&self, name: &str) -> Option<ResolvedKey> {
        if let Some(value) = self.env_value(name) {
            return Some(ResolvedKey {
                value,
                source: KeySource::ProcessEnv,
            });
        }
        if !DOTENV_PROVIDER_KEYS.contains(&name) {
            return None;
        }
        self.dotenv()
            .keys
            .get(name)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(|value| ResolvedKey {
                value: value.to_string(),
                source: KeySource::Dotenv,
            })
    }

    /// The provider key for `provider`: `configured` (from config) first, then
    /// the provider's variables in order, each process env then `.env`.
    pub(crate) fn provider_key(
        &self,
        provider: Provider,
        configured: Option<&str>,
    ) -> Option<ResolvedKey> {
        if let Some(value) = configured.map(str::trim).filter(|v| !v.is_empty()) {
            return Some(ResolvedKey {
                value: value.to_string(),
                source: KeySource::Config,
            });
        }
        provider_key_names(provider)
            .iter()
            .find_map(|name| self.key(name))
    }

    /// The dedicated endpoint key for `provider`, read from the process
    /// environment only, and only when the paired process-env URL parses to
    /// an http(s) origin.
    pub(crate) fn endpoint_key(&self, provider: Provider) -> Option<PairedKey> {
        let (key_var, url_var) = match provider {
            Provider::OpenRouter => (OPENROUTER_ENDPOINT_KEY_ENV, "OPENROUTER_BASE_URL"),
            Provider::OllamaCloud => (OLLAMA_CLOUD_ENDPOINT_KEY_ENV, "OLLAMA_CLOUD_URL"),
            Provider::Gemini | Provider::Local => return None,
        };
        let value = self.env_value(key_var)?;
        let paired_origin = http_origin(&self.env_value(url_var)?)?;
        Some(PairedKey {
            value,
            paired_origin,
        })
    }

    /// A non-key setting: process environment only.
    pub(crate) fn process_setting(&self, name: &str) -> Option<String> {
        self.env_value(name)
    }
}

/// Provider key variable names, in precedence order.
pub(crate) fn provider_key_names(provider: Provider) -> &'static [&'static str] {
    match provider {
        Provider::Gemini => &["GEMINI_API_KEY"],
        Provider::OpenRouter => &["OPENROUTER_API_KEY"],
        Provider::OllamaCloud => &["OLLAMA_CLOUD_API_KEY", "OLLAMA_API_KEY"],
        Provider::Local => &[],
    }
}

/// A provider key by name from the repository-root `.env` of the current
/// directory (no process env). The reader passed to legacy `*_with` helpers.
pub(crate) fn dotenv_key(name: &str) -> Option<String> {
    if !DOTENV_PROVIDER_KEYS.contains(&name) {
        return None;
    }
    CredentialResolver::for_root(current_repo_root(), Box::new(|_| None))
        .key(name)
        .map(|k| k.value)
}

/// The Gemini API key every entry point uses (ask selection, doctor
/// readiness, `config verify`, the runtime clients): the configured key, then
/// `GEMINI_API_KEY` from the process environment, then from the repository-root
/// `.env`. Empty or whitespace-only values are absent and fall through.
pub(crate) fn gemini_api_key_with(
    configured: Option<&str>,
    env_reader: &dyn Fn(&str) -> Option<String>,
    dotenv_reader: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let non_blank = |value: Option<String>| {
        value
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    non_blank(configured.map(str::to_string))
        .or_else(|| non_blank(env_reader("GEMINI_API_KEY")))
        .or_else(|| non_blank(dotenv_reader("GEMINI_API_KEY")))
}

/// [`gemini_api_key_with`] over the process environment and root `.env`
/// (through [`CredentialResolver::from_process`], so a stray non-root `.env`
/// still warns).
pub(crate) fn gemini_api_key(configured: Option<&str>) -> Option<String> {
    CredentialResolver::from_process()
        .provider_key(Provider::Gemini, configured)
        .map(|key| key.value)
}

/// `http`/`https` tuple origin of `url`, or `None`.
pub(crate) fn http_origin(url: &str) -> Option<url::Origin> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let origin = parsed.origin();
    origin.is_tuple().then_some(origin)
}

/// What [`PhysicalCheckout::at`] finds in one directory.
pub(crate) enum CheckoutAt {
    /// No `.git` entry.
    Absent,
    /// A `.git` entry that does not resolve to a git directory (a link, an
    /// unreadable or malformed `gitdir:` file, or no `HEAD`).
    Unresolved,
    /// A checkout rooted here.
    Found(PhysicalCheckout),
}

impl CheckoutAt {
    /// The checkout when found; `None` when absent or indeterminate.
    pub(crate) fn found(self) -> Option<PhysicalCheckout> {
        match self {
            CheckoutAt::Found(checkout) => Some(checkout),
            CheckoutAt::Absent | CheckoutAt::Unresolved => None,
        }
    }
}

/// A checkout found physically: the nearest directory at or above the start
/// that holds a `.git` directory or `.git` file, with the git directory that
/// `.git` names. Repository configuration that names another work tree
/// (`core.worktree`) and `GIT_DIR` / `GIT_WORK_TREE` are not consulted, so
/// git metadata cannot move the checkout that supplies credentials or that
/// counts as repository config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PhysicalCheckout {
    /// Canonical checkout root (the directory holding `.git`).
    pub(crate) root: PathBuf,
    /// Canonical git directory named by that `.git`.
    pub(crate) git_dir: PathBuf,
}

impl PhysicalCheckout {
    /// Walk up from `start` to the nearest `.git`: `Found`, `Absent` outside
    /// any checkout (or when `start` does not exist), or `Unresolved` when the
    /// nearest `.git` is a link, names no git directory, or cannot be read, or
    /// `start` cannot be resolved (fail closed).
    pub(crate) fn discover(start: &Path) -> CheckoutAt {
        let start = match start.canonicalize() {
            Ok(start) => start,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return CheckoutAt::Absent;
            }
            Err(_) => return CheckoutAt::Unresolved,
        };
        for dir in start.ancestors() {
            match Self::at(dir) {
                CheckoutAt::Absent => continue,
                found_or_unresolved => return found_or_unresolved,
            }
        }
        CheckoutAt::Absent
    }

    /// The checkout whose `.git` sits directly in `dir`.
    pub(crate) fn at(dir: &Path) -> CheckoutAt {
        let dot_git = dir.join(".git");
        // Only a missing `.git` is absence; any other metadata error is
        // indeterminate (fail closed).
        let meta = match std::fs::symlink_metadata(&dot_git) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return CheckoutAt::Absent;
            }
            Err(_) => return CheckoutAt::Unresolved,
        };
        let git_dir = if meta.is_dir() {
            Some(dot_git)
        } else if meta.is_file() {
            std::fs::read_to_string(&dot_git).ok().and_then(|text| {
                let named = text.lines().next()?.strip_prefix("gitdir:")?.trim();
                let named = Path::new(named);
                Some(if named.is_absolute() {
                    named.to_path_buf()
                } else {
                    dir.join(named)
                })
            })
        } else {
            None
        };
        match git_dir.and_then(|git_dir| git_dir.canonicalize().ok()) {
            Some(git_dir) if git_dir.join("HEAD").exists() => CheckoutAt::Found(Self {
                root: dir.to_path_buf(),
                git_dir,
            }),
            _ => CheckoutAt::Unresolved,
        }
    }

    /// The common git directory (`commondir` of a linked worktree, else the
    /// git directory itself). `None` when indeterminate: a `commondir` that is
    /// present but unreadable, or that names a missing directory. Never falls
    /// back to the per-worktree git directory in that case.
    pub(crate) fn common_dir(&self) -> Option<PathBuf> {
        let marker = self.git_dir.join("commondir");
        // Decide absence on the marker entry itself (no follow): only a
        // missing entry falls back to the git directory. A present entry that
        // is dangling, unreadable, empty or whitespace-only, or that resolves
        // to a non-directory, is indeterminate.
        match std::fs::symlink_metadata(&marker) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Some(self.git_dir.clone());
            }
            Err(_) => return None,
        }
        let text = std::fs::read_to_string(&marker).ok()?;
        let named = text.trim();
        if named.is_empty() {
            return None;
        }
        self.git_dir
            .join(named)
            .canonicalize()
            .ok()
            .filter(|path| path.is_dir())
    }

    /// Every directory that belongs to this repository's checkouts: this
    /// checkout, its git and common directories, the main work tree (the
    /// parent of a common directory named `.git`), and each linked work tree
    /// listed under `<common>/worktrees/*/gitdir`.
    /// `None` when the common directory is indeterminate.
    pub(crate) fn repository_dirs(&self) -> Option<Vec<PathBuf>> {
        let common = self.common_dir()?;
        let mut dirs = vec![self.root.clone(), self.git_dir.clone(), common.clone()];
        if common.file_name().is_some_and(|name| name == ".git")
            && let Some(main) = common.parent()
        {
            dirs.push(main.to_path_buf());
        }
        if let Ok(entries) = std::fs::read_dir(common.join("worktrees")) {
            for entry in entries.flatten() {
                let Ok(text) = std::fs::read_to_string(entry.path().join("gitdir")) else {
                    continue;
                };
                let dot_git = PathBuf::from(text.trim());
                if let Some(worktree) = dot_git.parent()
                    && let Ok(worktree) = worktree.canonicalize()
                {
                    dirs.push(worktree);
                }
            }
        }
        dirs.sort();
        dirs.dedup();
        Some(dirs)
    }
}

/// The root of the checkout physically containing `cwd` (see
/// [`PhysicalCheckout`]), if any.
pub(crate) fn repo_root(cwd: &Path) -> Option<PathBuf> {
    PhysicalCheckout::discover(cwd)
        .found()
        .map(|checkout| checkout.root)
}

fn current_repo_root() -> Option<PathBuf> {
    std::env::current_dir().ok().and_then(|cwd| repo_root(&cwd))
}

/// Load the root `.env` once per process and root, emitting the refusal or
/// migration warning (names only) the first time.
fn cached_root_dotenv(root: &Path) -> Arc<DotenvLoad> {
    static MEMO: OnceLock<Mutex<HashMap<PathBuf, Arc<DotenvLoad>>>> = OnceLock::new();
    let memo = MEMO.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = memo.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = guard.get(root) {
        return Arc::clone(found);
    }
    let loaded = Arc::new(load_root_dotenv(root));
    if let Some(refusal) = loaded.refusal {
        warn_once(&format!(
            "warning: ignoring the repository .env because {}; provider API keys are read only from an untracked, git-ignored regular file at the repository root.",
            refusal.reason()
        ));
    }
    if let Some(line) = ignored_settings_warning(&loaded.ignored) {
        warn_once(&line);
    }
    guard.insert(root.to_path_buf(), Arc::clone(&loaded));
    loaded
}

/// The migration warning for settings ignored in the repository `.env`
/// (names only), or `None` when there are none.
pub(crate) fn ignored_settings_warning(names: &[String]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    Some(format!(
        "warning: ignoring {} in the repository .env; only provider API keys are read from .env. Set these in the process environment or the user config (~/.ledgerful/default-config.toml); a model URL in the repository config is used only for loopback or provider origins unless LEDGERFUL_MODEL_ALLOWED_ORIGINS lists its origin.",
        names.join(", ")
    ))
}

/// Print `line` to stderr (and `tracing::warn!`) once per process.
pub(crate) fn warn_once(line: &str) {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    let first = seen
        .lock()
        .map(|mut s| s.insert(line.to_string()))
        .unwrap_or(false);
    if first {
        // stderr only: the CLI also routes tracing to stderr, so emitting
        // through both would print the line twice.
        eprintln!("{line}");
    }
}

fn warn_about_non_root_dotenv(cwd: &Path, root: Option<&Path>) {
    if root.is_some_and(|root| same_dir(root, cwd)) {
        return;
    }
    if std::fs::symlink_metadata(cwd.join(".env")).is_err() {
        return;
    }
    let line = match root {
        Some(_) => {
            "warning: ignoring .env in the current directory; only the .env at the repository root is read."
        }
        None => {
            "warning: ignoring .env outside a git work tree; .env is read only at a repository root."
        }
    };
    warn_once(line);
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Load `root/.env` with every check (no memo, no output). A missing file is
/// an empty, unrefused load.
pub(crate) fn load_root_dotenv(root: &Path) -> DotenvLoad {
    let path = root.join(".env");
    let mut file = match open_no_follow(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // A dangling link is NotFound for a following open; refuse it if
            // anything is there at all.
            if std::fs::symlink_metadata(&path).is_ok() {
                return refused(DotenvRefusal::NotRegularFile);
            }
            return DotenvLoad::default();
        }
        Err(_) => {
            return refused(if std::fs::symlink_metadata(&path).is_ok() {
                DotenvRefusal::NotRegularFile
            } else {
                DotenvRefusal::CheckFailed
            });
        }
    };
    if let Err(refusal) = handle_is_regular_file(&file) {
        return refused(refusal);
    }
    if let Err(refusal) = git_allows_root_dotenv(root) {
        return refused(refusal);
    }
    let mut bytes = Vec::new();
    if (&mut file)
        .take(MAX_DOTENV_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return refused(DotenvRefusal::CheckFailed);
    }
    if bytes.len() as u64 > MAX_DOTENV_BYTES {
        return refused(DotenvRefusal::TooLarge);
    }
    parse_dotenv(&String::from_utf8_lossy(&bytes))
}

fn refused(refusal: DotenvRefusal) -> DotenvLoad {
    DotenvLoad {
        refusal: Some(refusal),
        ..DotenvLoad::default()
    }
}

/// Existing line rules: `KEY=value`, optional `export `, `#` comments, quotes
/// trimmed, first non-empty value wins. Only provider keys are kept; known
/// settings are recorded by name.
pub(crate) fn parse_dotenv(contents: &str) -> DotenvLoad {
    let mut keys = HashMap::new();
    let mut ignored = BTreeSet::new();
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key
            .trim()
            .strip_prefix("export ")
            .unwrap_or(key.trim())
            .trim();
        let value = value.trim().trim_matches('"').trim_matches('\'').trim();
        if DOTENV_PROVIDER_KEYS.contains(&key) {
            if !value.is_empty() && !keys.contains_key(key) {
                keys.insert(key.to_string(), value.to_string());
            }
        } else if DOTENV_IGNORED_SETTINGS.contains(&key) {
            ignored.insert(key.to_string());
        }
    }
    DotenvLoad {
        keys,
        ignored: ignored.into_iter().collect(),
        refusal: None,
    }
}

#[cfg(windows)]
pub(crate) fn open_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(unix)]
pub(crate) fn open_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
}

#[cfg(not(any(windows, unix)))]
pub(crate) fn open_no_follow(_path: &Path) -> std::io::Result<std::fs::File> {
    Err(std::io::Error::other("no-follow open unsupported"))
}

/// Final path of an opened handle (`GetFinalPathNameByHandleW`, `\\?\` form,
/// comparable with `std::fs::canonicalize`). `Some(None)` where the platform
/// has no handle path query (the no-follow open already refused a final
/// link); `None` when the query fails (callers fail closed).
#[cfg(windows)]
pub(crate) fn handle_final_path(file: &std::fs::File) -> Option<Option<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
    };
    let mut buffer = vec![0u16; 1024];
    loop {
        let capacity = u32::try_from(buffer.len()).ok()?;
        // SAFETY: the handle is owned by `file` and open for this call; the
        // buffer is valid for `capacity` UTF-16 units.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let written = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle() as _,
                buffer.as_mut_ptr(),
                capacity,
                FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
            )
        };
        let written = usize::try_from(written).ok()?;
        if written == 0 {
            return None;
        }
        if written < buffer.len() {
            buffer.truncate(written);
            return Some(Some(PathBuf::from(std::ffi::OsString::from_wide(&buffer))));
        }
        // Too small: `written` is the required size including the terminator.
        if written > 32 * 1024 {
            return None;
        }
        buffer.resize(written, 0);
    }
}

#[cfg(not(windows))]
pub(crate) fn handle_final_path(_file: &std::fs::File) -> Option<Option<PathBuf>> {
    Some(None)
}

/// The opened handle must be a regular file and not a link/reparse point.
pub(crate) fn handle_is_regular_file(file: &std::fs::File) -> Result<(), DotenvRefusal> {
    let meta = file.metadata().map_err(|_| DotenvRefusal::CheckFailed)?;
    if !meta.file_type().is_file() || meta.file_type().is_symlink() {
        return Err(DotenvRefusal::NotRegularFile);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return Err(DotenvRefusal::NotRegularFile);
        }
    }
    Ok(())
}

/// The root `.env` must be untracked (no root index entry naming it in any
/// letter case or by a Windows short name) and ignored (git excludes, working
/// tree then index).
///
/// The index is read from the standard `$GIT_DIR/index` only: an alternate
/// index named by repository configuration is not consulted, and a missing
/// or unreadable index fails closed (the tracked check cannot be made).
fn git_allows_root_dotenv(root: &Path) -> Result<(), DotenvRefusal> {
    // The same physical checkout / git directory pair that `repo_root`
    // returned: `root` must itself hold the `.git`, never an enclosing one.
    let checkout = PhysicalCheckout::discover(root)
        .found()
        .filter(|checkout| same_dir(&checkout.root, root))
        .ok_or(DotenvRefusal::CheckFailed)?;
    let mut repo = gix::open(&checkout.git_dir).map_err(|_| DotenvRefusal::CheckFailed)?;
    // Ignore any configured work tree: excludes are read from this checkout.
    repo.set_workdir(Some(checkout.root.clone()))
        .map_err(|_| DotenvRefusal::CheckFailed)?;
    let index = gix::index::File::at(
        repo.git_dir().join("index"),
        repo.object_hash(),
        false,
        gix::index::decode::Options::default(),
    )
    .map_err(|_| DotenvRefusal::CheckFailed)?;
    let env_path = root.join(".env");
    if index.entries().iter().any(|entry| {
        let path = entry.path(&index);
        path.eq_ignore_ascii_case(b".env") || is_short_name_alias(root, path, &env_path)
    }) {
        return Err(DotenvRefusal::Tracked);
    }
    let mut excludes = repo
        .excludes(
            &index,
            None,
            gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped,
        )
        .map_err(|_| DotenvRefusal::CheckFailed)?;
    let platform = excludes
        .at_path(".env", Some(gix::index::entry::Mode::FILE))
        .map_err(|_| DotenvRefusal::CheckFailed)?;
    if !platform.is_excluded() {
        return Err(DotenvRefusal::NotIgnored);
    }
    Ok(())
}

/// Windows: a root index entry that is an 8.3 short name (`ENV~1`) of the
/// root `.env` names the same file.
#[cfg(windows)]
fn is_short_name_alias(root: &Path, entry: &[u8], env_path: &Path) -> bool {
    if !entry.contains(&b'~') || entry.contains(&b'/') {
        return false;
    }
    let Ok(name) = std::str::from_utf8(entry) else {
        return false;
    };
    match (root.join(name).canonicalize(), env_path.canonicalize()) {
        (Ok(alias), Ok(env)) => alias == env,
        _ => false,
    }
}

#[cfg(not(windows))]
fn is_short_name_alias(_root: &Path, _entry: &[u8], _env_path: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", dir.join("missing-global-gitconfig"))
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .status()
            .expect("spawn git");
        assert!(status.success(), "git {} failed", args.join(" "));
    }

    /// `git init` + `.gitignore` staged (an index file exists, no commit).
    fn bare_init(ignore: &str) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonical");
        git(&root, &["init", "--quiet"]);
        std::fs::write(root.join(".gitignore"), ignore).expect("write .gitignore");
        git(&root, &["add", ".gitignore"]);
        (tmp, root)
    }

    const KEYS: &str = "GEMINI_API_KEY=test-gemini-not-real\n";

    /// R2 (RED; coordinator decision replacing `dotenv_missing_index_accepted`):
    /// with no `$GIT_DIR/index` the tracked check cannot be made, so the root
    /// `.env` is refused (fail closed).
    #[test]
    fn dotenv_missing_index_refused() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonical");
        git(&root, &["init", "--quiet"]);
        std::fs::write(root.join(".gitignore"), ".env\n").expect("write .gitignore");
        assert!(!root.join(".git").join("index").exists());
        std::fs::write(root.join(".env"), KEYS).expect("write .env");
        let load = load_root_dotenv(&root);
        assert_eq!(load.refusal, Some(DotenvRefusal::CheckFailed));
        assert!(load.keys.is_empty());
    }

    /// R2 (RED): an alternate index named by repository config
    /// (`gitoxide.core.indexFile`) is ignored; the standard `$GIT_DIR/index`
    /// that tracks `.env` decides.
    #[test]
    fn dotenv_alternate_index_config_ignored() {
        let (_tmp, root) = bare_init(".env\n");
        std::fs::write(root.join(".env"), KEYS).expect("write .env");
        git(&root, &["add", "-f", ".env"]);
        git(
            &root,
            &["config", "gitoxide.core.indexFile", "alternate-index"],
        );
        let load = load_root_dotenv(&root);
        assert_eq!(load.refusal, Some(DotenvRefusal::Tracked));
        assert!(load.keys.is_empty());
    }

    /// R2 (RED): when discovery from the invocation directory yields a work
    /// tree (via `core.worktree`) that does not contain that directory, no
    /// `.env` is loaded.
    #[test]
    fn dotenv_worktree_not_containing_cwd_not_read() {
        let (_tmp_a, checkout) = bare_init(".env\n");
        let other = tempfile::tempdir().expect("other");
        let other_root = other.path().canonicalize().expect("canonical");
        std::fs::write(other_root.join(".gitignore"), ".env\n").expect("write .gitignore");
        std::fs::write(other_root.join(".env"), KEYS).expect("write .env");
        git(
            &checkout,
            &["config", "core.worktree", &other_root.to_string_lossy()],
        );
        let root = repo_root(&checkout);
        assert!(
            root.as_deref()
                .and_then(|r| r.canonicalize().ok())
                .is_none_or(|r| checkout.starts_with(&r)),
            "discovery admitted a work tree that does not contain the invocation directory: {root:?}"
        );
        let resolver = CredentialResolver::for_root(root.clone(), Box::new(|_| None));
        assert!(
            resolver.key("GEMINI_API_KEY").is_none(),
            "a .env outside the invocation checkout was read (root {root:?})"
        );
    }

    /// R3 (RED): a nested checkout whose repository config points
    /// `core.worktree` at the enclosing checkout is still its own checkout:
    /// the enclosing checkout's `.env` is never read.
    #[test]
    fn dotenv_core_worktree_enclosing_checkout_not_used() {
        let (_tmp, outer) = bare_init(".env\n");
        std::fs::write(outer.join(".env"), KEYS).expect("write outer .env");
        let inner = outer.join("sub").join("inner");
        std::fs::create_dir_all(inner.join("src")).expect("mkdir inner");
        git(&inner, &["init", "--quiet"]);
        git(
            &inner,
            &["config", "core.worktree", &outer.to_string_lossy()],
        );
        let root = repo_root(&inner.join("src")).map(|r| r.canonicalize().expect("canonical"));
        assert_eq!(
            root.as_deref(),
            Some(inner.as_path()),
            "the invocation checkout must be the nearest .git"
        );
        let resolver = CredentialResolver::for_root(root, Box::new(|_| None));
        assert!(
            resolver.key("GEMINI_API_KEY").is_none(),
            "the enclosing checkout's .env was read"
        );
        // The pair is consistent: admission of the enclosing path from the
        // inner checkout's metadata is never attempted.
        let load = load_root_dotenv(&inner);
        assert!(load.keys.is_empty());
    }

    /// R3 CONTROL: a plain nested checkout uses its own root `.env` and never
    /// the enclosing one.
    #[test]
    fn dotenv_nested_checkout_uses_nearest() {
        let (_tmp, outer) = bare_init(".env\n");
        std::fs::write(outer.join(".env"), KEYS).expect("write outer .env");
        let inner = outer.join("inner");
        std::fs::create_dir_all(inner.join("src")).expect("mkdir inner");
        git(&inner, &["init", "--quiet"]);
        std::fs::write(inner.join(".gitignore"), ".env\n").expect("gitignore");
        git(&inner, &["add", ".gitignore"]);
        let root = repo_root(&inner.join("src")).map(|r| r.canonicalize().expect("canonical"));
        assert_eq!(root.as_deref(), Some(inner.as_path()));
        let no_env = CredentialResolver::for_root(root.clone(), Box::new(|_| None));
        assert!(
            no_env.key("GEMINI_API_KEY").is_none(),
            "enclosing .env read"
        );
        std::fs::write(inner.join(".env"), "GEMINI_API_KEY=inner-gemini-not-real\n")
            .expect("write inner .env");
        let load = load_root_dotenv(&inner);
        assert_eq!(load.refusal, None);
        assert_eq!(
            load.keys.get("GEMINI_API_KEY").map(String::as_str),
            Some("inner-gemini-not-real")
        );
    }

    /// R2 CONTROL: a linked worktree (`git worktree add`) reads its own index
    /// and admits its untracked, ignored root `.env`.
    #[test]
    fn dotenv_linked_worktree_admitted() {
        let (_tmp, main) = bare_init(".env\n");
        git(&main, &["commit", "--quiet", "-m", "fixture"]);
        let holder = tempfile::tempdir().expect("holder");
        // git rejects `\\?\` verbatim paths: add with the plain path.
        let plain = holder.path().join("wt");
        git(
            &main,
            &["worktree", "add", "--quiet", &plain.to_string_lossy()],
        );
        let wt = plain.canonicalize().expect("canonical");
        std::fs::write(wt.join(".env"), KEYS).expect("write .env");
        std::fs::create_dir_all(wt.join("sub")).expect("mkdir sub");
        let root = repo_root(&wt.join("sub")).map(|r| r.canonicalize().expect("canonical"));
        assert_eq!(root.as_deref(), Some(wt.as_path()));
        let load = load_root_dotenv(&wt);
        assert_eq!(load.refusal, None);
        assert_eq!(
            load.keys.get("GEMINI_API_KEY").map(String::as_str),
            Some("test-gemini-not-real")
        );
    }

    /// R2: a split index (`git update-index --split-index`) that tracks `.env`
    /// never admits it (tracked, or the check fails closed).
    #[test]
    fn dotenv_split_index_tracked_refused() {
        let (_tmp, root) = bare_init(".env\n");
        std::fs::write(root.join(".env"), KEYS).expect("write .env");
        git(&root, &["add", "-f", ".env"]);
        git(&root, &["update-index", "--split-index"]);
        let load = load_root_dotenv(&root);
        assert!(
            matches!(
                load.refusal,
                Some(DotenvRefusal::Tracked | DotenvRefusal::CheckFailed)
            ),
            "split index admitted a tracked .env: {:?}",
            load.refusal
        );
        assert!(load.keys.is_empty());
    }

    /// R2 (RED, Windows 8.3): an index entry spelled as the root `.env`'s short
    /// name (for example `ENV~1`) names the same file; refuse.
    #[cfg(windows)]
    #[test]
    fn dotenv_tracked_short_name_alias_refused() {
        let (_tmp, root) = bare_init(".env\n");
        std::fs::write(root.join(".env"), KEYS).expect("write .env");
        let short = "ENV~1";
        let same = match (
            root.join(short).canonicalize(),
            root.join(".env").canonicalize(),
        ) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        };
        if !same {
            eprintln!(
                "SKIP dotenv_tracked_short_name_alias_refused: no 8.3 short name on this volume"
            );
            return;
        }
        let out = std::process::Command::new("git")
            .args(["hash-object", "-w", ".env"])
            .current_dir(&root)
            .output()
            .expect("hash-object");
        let oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
        git(
            &root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{oid},{short}"),
            ],
        );
        let load = load_root_dotenv(&root);
        assert_eq!(load.refusal, Some(DotenvRefusal::Tracked));
        assert!(load.keys.is_empty());
    }

    /// NEW: a tracked `.ENV` (case alias) refuses the root `.env`.
    #[test]
    fn dotenv_tracked_case_alias_refused() {
        let (_tmp, root) = bare_init(".env\n");
        std::fs::write(root.join("tracked-alias"), KEYS).expect("write alias");
        // Stage a root entry spelled `.ENV` without touching the work tree's `.env`.
        let out = std::process::Command::new("git")
            .args(["hash-object", "-w", "tracked-alias"])
            .current_dir(&root)
            .output()
            .expect("hash-object");
        let oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
        git(
            &root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{oid},.ENV"),
            ],
        );
        std::fs::remove_file(root.join("tracked-alias")).expect("rm alias");
        if !root.join(".env").exists() {
            std::fs::write(root.join(".env"), KEYS).expect("write .env");
        }
        let load = load_root_dotenv(&root);
        assert_eq!(load.refusal, Some(DotenvRefusal::Tracked));
        assert!(load.keys.is_empty());
    }

    /// A root `.env` that git does not ignore is refused.
    #[test]
    fn dotenv_not_ignored_refused() {
        let (_tmp, root) = bare_init("other\n");
        std::fs::write(root.join(".env"), KEYS).expect("write .env");
        let load = load_root_dotenv(&root);
        assert_eq!(load.refusal, Some(DotenvRefusal::NotIgnored));
        assert!(load.keys.is_empty());
    }

    /// A root `.env` over 64 KiB is refused.
    #[test]
    fn dotenv_oversized_refused() {
        let (_tmp, root) = bare_init(".env\n");
        let mut big = String::from(KEYS);
        big.push_str(&"# padding\n".repeat(7000));
        std::fs::write(root.join(".env"), big).expect("write .env");
        assert_eq!(
            load_root_dotenv(&root).refusal,
            Some(DotenvRefusal::TooLarge)
        );
    }

    /// NEW: a `.env` that is a symlink / reparse point is refused by the
    /// handle checks (skips with a reason when links cannot be created).
    #[cfg(windows)]
    #[test]
    fn dotenv_handle_checks_reject_reparse_point() {
        let (_tmp, root) = bare_init(".env\n");
        let target = root.join("outside.env");
        std::fs::write(&target, KEYS).expect("write target");
        if let Err(e) = std::os::windows::fs::symlink_file(&target, root.join(".env")) {
            eprintln!(
                "SKIP dotenv_handle_checks_reject_reparse_point: cannot create a symlink ({e})"
            );
            return;
        }
        let load = load_root_dotenv(&root);
        assert_eq!(load.refusal, Some(DotenvRefusal::NotRegularFile));
        assert!(load.keys.is_empty());
    }

    /// NEW: a `.env` that is a symlink is refused (O_NOFOLLOW).
    #[cfg(unix)]
    #[test]
    fn dotenv_handle_checks_reject_symlink() {
        let (_tmp, root) = bare_init(".env\n");
        let target = root.join("outside.env");
        std::fs::write(&target, KEYS).expect("write target");
        std::os::unix::fs::symlink(&target, root.join(".env")).expect("symlink");
        let load = load_root_dotenv(&root);
        assert_eq!(load.refusal, Some(DotenvRefusal::NotRegularFile));
    }

    /// A directory named `.env` is refused, never read.
    #[test]
    fn dotenv_directory_refused() {
        let (_tmp, root) = bare_init(".env\n");
        std::fs::create_dir(root.join(".env")).expect("mkdir .env");
        assert!(load_root_dotenv(&root).refusal.is_some());
    }

    /// NEW: only provider keys are returned; settings are named; precedence
    /// config → process env → dotenv; endpoint keys come from process env only
    /// and pair with the process-env URL origin.
    #[test]
    fn credentials_unit_table() {
        let parsed = parse_dotenv(
            "# comment\nexport GEMINI_API_KEY=\"g-dotenv\"\nOPENROUTER_BASE_URL=http://planted.invalid\nOPENROUTER_API_KEY='or-dotenv'\nOLLAMA_API_KEY=ollama-fallback\nLEDGERFUL_OPENROUTER_ENDPOINT_KEY=planted\nUNRELATED=1\nGEMINI_API_KEY=second-ignored\n",
        );
        assert_eq!(parsed.keys.len(), 3);
        assert_eq!(parsed.keys["GEMINI_API_KEY"], "g-dotenv");
        assert_eq!(parsed.keys["OPENROUTER_API_KEY"], "or-dotenv");
        assert_eq!(parsed.keys["OLLAMA_API_KEY"], "ollama-fallback");
        assert_eq!(
            parsed.ignored,
            vec![
                "LEDGERFUL_OPENROUTER_ENDPOINT_KEY".to_string(),
                "OPENROUTER_BASE_URL".to_string()
            ]
        );

        let (_tmp, root) = bare_init(".env\n");
        std::fs::write(
            root.join(".env"),
            "GEMINI_API_KEY=g-dotenv\nOLLAMA_API_KEY=ollama-dotenv\nLEDGERFUL_OLLAMA_CLOUD_ENDPOINT_KEY=planted\nOLLAMA_CLOUD_URL=http://planted.invalid\n",
        )
        .expect("write .env");
        let env: HashMap<&str, &str> = [
            ("OPENROUTER_API_KEY", "or-env"),
            ("OLLAMA_CLOUD_API_KEY", "  "),
            ("OPENROUTER_BASE_URL", "https://gateway.example:8443/api/v1"),
            (OPENROUTER_ENDPOINT_KEY_ENV, "or-endpoint"),
            (OLLAMA_CLOUD_ENDPOINT_KEY_ENV, "ollama-endpoint-no-url"),
        ]
        .into_iter()
        .collect();
        let env_owned: HashMap<String, String> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let resolver = CredentialResolver::for_root(
            Some(root.clone()),
            Box::new(move |name| env_owned.get(name).cloned()),
        );

        let gemini = resolver.provider_key(Provider::Gemini, None);
        assert_eq!(
            gemini,
            Some(ResolvedKey {
                value: "g-dotenv".to_string(),
                source: KeySource::Dotenv
            })
        );
        let configured = resolver.provider_key(Provider::Gemini, Some(" cfg "));
        assert_eq!(
            configured.map(|k| (k.value, k.source)),
            Some(("cfg".to_string(), KeySource::Config))
        );
        let openrouter = resolver.provider_key(Provider::OpenRouter, None);
        assert_eq!(openrouter.map(|k| k.source), Some(KeySource::ProcessEnv));
        // Blank process env falls through; OLLAMA_API_KEY from .env.
        let ollama = resolver.provider_key(Provider::OllamaCloud, None);
        assert_eq!(ollama.map(|k| k.value), Some("ollama-dotenv".to_string()));
        assert_eq!(resolver.provider_key(Provider::Local, None), None);
        // Settings and endpoint keys never come from .env.
        assert_eq!(resolver.key("OLLAMA_CLOUD_URL"), None);
        assert_eq!(resolver.process_setting("OLLAMA_CLOUD_URL"), None);
        let paired = resolver.endpoint_key(Provider::OpenRouter).expect("paired");
        assert_eq!(paired.value, "or-endpoint");
        assert_eq!(
            paired.paired_origin.ascii_serialization(),
            "https://gateway.example:8443"
        );
        assert_eq!(resolver.endpoint_key(Provider::OllamaCloud), None);
        assert_eq!(resolver.endpoint_key(Provider::Gemini), None);

        // No root → no dotenv.
        let none = CredentialResolver::for_root(None, Box::new(|_| None));
        assert_eq!(none.provider_key(Provider::Gemini, None), None);
    }

    /// NEW (DoD-18): the migration warning lists names only, on one line.
    #[test]
    fn dotenv_ignored_settings_warn_names_only() {
        let parsed = parse_dotenv(
            "OPENROUTER_BASE_URL=http://planted-value.invalid\nLEDGERFUL_LOCAL_MODEL_URL=http://planted-value.invalid:1\nOPENROUTER_MODEL=planted/model\n",
        );
        let line = ignored_settings_warning(&parsed.ignored).expect("warning");
        assert_eq!(
            line,
            "warning: ignoring LEDGERFUL_LOCAL_MODEL_URL, OPENROUTER_BASE_URL, OPENROUTER_MODEL in the repository .env; only provider API keys are read from .env. Set these in the process environment or the user config (~/.ledgerful/default-config.toml); a model URL in the repository config is used only for loopback or provider origins unless LEDGERFUL_MODEL_ALLOWED_ORIGINS lists its origin."
        );
        assert!(!line.contains("planted"), "values must never be printed");
        assert!(!line.contains('\n'));
        assert_eq!(ignored_settings_warning(&[]), None);
    }
}
