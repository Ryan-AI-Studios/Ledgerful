use crate::config::error::ConfigError;
use crate::config::machine::{self, AnswersMode, MachineFile, MachineModels};
use crate::config::model::Config;
use crate::config::validate::validate_config;
use crate::state::layout::Layout;

pub use crate::config::plaintext_secret::doctor_plaintext_secret_findings;
use miette::Result;
use std::fs;
use tracing::warn;

/// Loads the configuration from the workspace root.
/// If the configuration file does not exist, it returns the default configuration.
///
/// Unknown keys are silently dropped at the serde layer (no `deny_unknown_fields` —
/// 0094 deliberately keeps old configs loadable). Call
/// [`load_config_with_unknown_keys`] when the caller needs the ignored-key list
/// for doctor reporting.
pub fn load_config(layout: &Layout) -> Result<Config> {
    let (config, _unknown) = load_config_with_unknown_keys(layout)?;
    Ok(config)
}

/// Greppable 0243 absorb: warn and continue with defaults (do not hide history errors).
pub const CONFIG_LOAD_WARN: &str = "config load failed; using defaults";

pub fn load_config_or_default_warn(layout: &Layout) -> Config {
    match load_config(layout) {
        Ok(c) => c,
        Err(e) => {
            warn!(error = %e, "{CONFIG_LOAD_WARN}");
            eprintln!("warning: {CONFIG_LOAD_WARN}");
            Config::default()
        }
    }
}

/// Like [`load_config`], but also returns sorted unknown/ignored key paths
/// discovered via `serde_ignored` (DoD-8). Empty when the file is missing or
/// fully understood.
///
/// **Do not** add `#[serde(deny_unknown_fields)]` on `Config`: that converts a
/// doctor warning into a hard failure for every user holding an old config.
pub fn load_config_with_unknown_keys(layout: &Layout) -> Result<(Config, Vec<String>)> {
    // 0614 D1: host-named config origins are scoped to the configuration
    // loaded now. The new set is built and validated first, then published in
    // one replacement: the validated set on success, the empty set on any
    // error. A concurrent reader sees the old or the new set, never a
    // cleared intermediate. The load's sequence number is taken before
    // anything is read, so a load that finishes late cannot overwrite a newer
    // load's set.
    let seq = crate::local_model::egress::begin_host_config_load();
    // The machine file is read apart from the project file, so a broken
    // project file cannot lift this machine's "off".
    let machine = machine::read_machine(layout);
    publish_loaded(
        seq,
        machine.models.answers_mode(),
        load_config_and_host_urls(layout, &machine),
    )
}

/// Publish the outcome of the load numbered `seq`: its host URLs on success,
/// the empty set on error, and the machine's answers mode either way.
/// Returns the loaded config (or the error).
pub(crate) fn publish_loaded(
    seq: u64,
    answers: Option<AnswersMode>,
    loaded: Result<LoadedWithHostUrls>,
) -> Result<(Config, Vec<String>)> {
    match loaded {
        Ok((loaded, host_urls)) => {
            crate::local_model::egress::publish_host_config(
                seq,
                host_urls.iter().map(String::as_str),
                answers,
            );
            Ok(loaded)
        }
        Err(error) => {
            crate::local_model::egress::publish_host_config(seq, std::iter::empty(), answers);
            Err(error)
        }
    }
}

/// For callers that go on after [`load_config`] failed: the defaults, with the
/// environment and this machine's model choice, which a broken project file must
/// not drop. Callers never log that error: it can quote the file.
pub(crate) fn config_of_machine_alone(layout: &Layout) -> Config {
    // Numbered before the file is read and published like any other load.
    let seq = crate::local_model::egress::begin_host_config_load();
    let machine = machine::read_machine(layout);
    let loaded = finalize_loaded(Config::default(), Vec::new(), &machine.models)
        .map(|loaded| (loaded, machine.models.host_urls()));
    publish_loaded(seq, machine.models.answers_mode(), loaded)
        .map(|(config, _)| config)
        .unwrap_or_default()
}

/// A loaded config with its unknown keys, plus the host-controlled model URLs.
pub(crate) type LoadedWithHostUrls = ((Config, Vec<String>), Vec<String>);

/// [`load_config_with_unknown_keys`] without publishing: the loaded config and
/// the model URLs of a host-controlled template (empty for repository config)
/// and those written in the machine file.
pub(crate) fn load_config_and_host_urls(
    layout: &Layout,
    machine: &MachineFile,
) -> Result<LoadedWithHostUrls> {
    let path = layout.config_file();

    let content = if path.exists() {
        // Repository config: names no host origin.
        fs::read_to_string(&path).map_err(|e| ConfigError::ReadFailed {
            path: path.to_string(),
            source: e,
        })?
    } else {
        let (content, host_controlled) = read_default_template(layout)?;
        let config: Config =
            toml::from_str(&content).map_err(|e| ConfigError::ParseFailed { source: e })?;
        // 0614 D1: model URLs in a user/global config file outside the
        // repository are host-controlled (a clone cannot write them), like
        // the process environment. Credentials still follow origin binding.
        // The registry is replaced on every load, so a reload that drops an
        // origin de-authorizes it; the caller publishes only after
        // validation.
        let mut host_urls: Vec<String> = if host_controlled {
            config_model_urls(&config)
                .into_iter()
                .map(str::to_string)
                .collect()
        } else {
            Vec::new()
        };
        // Only what the machine file literally contains, never the merged config.
        host_urls.extend(machine.models.host_urls());
        let loaded = finalize_loaded(config, Vec::new(), &machine.models)?;
        return Ok((loaded, host_urls));
    };

    let (config, unknown) = parse_project_toml(&content).map_err(|error| {
        let line = error_line(&content, &error)
            .map(|line| format!(", line {line}"))
            .unwrap_or_default();
        error.wrap_err(format!(
            "Cannot read the project config {path}{line}: fix or delete that file"
        ))
    })?;
    Ok((
        finalize_loaded(config, unknown, &machine.models)?,
        machine.models.host_urls(),
    ))
}

/// The default-config template text and whether it is host-controlled.
///
/// Trust is decided from the path as selected (`LEDGERFUL_DEFAULT_CONFIG` or
/// the home default) before any link is followed: if the selected path or
/// any of its ancestors lies inside the work tree, its repository or the
/// state directory, the file is repository config wherever a link points.
/// A host-controlled template is then opened without following a final link
/// (a link is not host-controlled), the opened handle must be a regular file
/// whose final path (Windows) is outside those roots, and the bytes are read
/// from that same handle. On Unix the roots are bound when they are classified
/// (a root confirmed absent is skipped) and the open walks the parent
/// directories through no-follow handles, refusing a template reached through a
/// bound root. A refused template is still read, as repository config.
fn read_default_template(layout: &Layout) -> Result<(String, bool)> {
    let Some(selected) = crate::config::defaults::default_config_template_path() else {
        return Ok((crate::config::defaults::DEFAULT_CONFIG.to_string(), false));
    };
    let selected = selected.as_std_path();
    if !selected.exists() {
        return Ok((crate::config::defaults::DEFAULT_CONFIG.to_string(), false));
    }
    let read_failed = |source: std::io::Error| ConfigError::ReadFailed {
        path: "global default config".to_string(),
        source,
    };
    match open_host_controlled(selected, layout) {
        Some(mut file) => {
            use std::io::Read;
            let mut content = String::new();
            file.read_to_string(&mut content).map_err(read_failed)?;
            Ok((content, true))
        }
        None => Ok((fs::read_to_string(selected).map_err(read_failed)?, false)),
    }
}

/// Open `selected` when it is a host-controlled file (see
/// [`read_default_template`] for the rule), else `None`.
pub(crate) fn open_host_controlled(
    selected: &std::path::Path,
    layout: &Layout,
) -> Option<std::fs::File> {
    canonical_repo_roots(layout)
        .filter(|roots| selected_outside_roots(selected, &roots.paths))
        .filter(|_| !same_repository_as_invocation(selected, layout))
        .and_then(|roots| open_host_template(selected, &roots))
}

/// True when any checkout enclosing the template belongs to the same
/// repository (same common git directory) as the invocation directory's or
/// the layout root's checkout. Repository identity, not directory names: this
/// covers a main checkout whose git directory is stored separately and a
/// submodule or nested repository inside it. Every ancestor directory of both
/// the selected (lexical) path and its canonical path is checked, not only
/// the nearest `.git`. A `.git` that does not resolve fails closed
/// (repository config).
fn same_repository_as_invocation(selected: &std::path::Path, layout: &Layout) -> bool {
    use crate::config::model::credentials::{CheckoutAt, PhysicalCheckout};
    let mut invocation: Vec<std::path::PathBuf> = Vec::new();
    for start in std::env::current_dir()
        .into_iter()
        .chain(std::iter::once(layout.root.as_std_path().to_path_buf()))
    {
        match PhysicalCheckout::discover(&start) {
            CheckoutAt::Absent => {}
            // An indeterminate invocation repository cannot prove any
            // template unrelated: not host-controlled.
            CheckoutAt::Unresolved => return true,
            CheckoutAt::Found(checkout) => {
                let Some(common) = checkout.common_dir() else {
                    return true;
                };
                invocation.push(common);
            }
        }
    }
    let Some(parent) = selected.parent() else {
        return true;
    };
    let starts = [std::path::absolute(parent).ok(), parent.canonicalize().ok()];
    for start in starts.iter().flatten() {
        for dir in start.ancestors() {
            match PhysicalCheckout::at(dir) {
                CheckoutAt::Absent => {}
                CheckoutAt::Unresolved => return true,
                CheckoutAt::Found(checkout) => match checkout.common_dir() {
                    // Indeterminate repository identity: fail closed.
                    None => return true,
                    Some(common) if invocation.contains(&common) => return true,
                    Some(_) => {}
                },
            }
        }
    }
    false
}

/// Canonical work tree, state directory and repository work tree. `None`
/// (fail closed) when one exists but cannot be resolved. On Unix every root is
/// also bound (held handle and identity); a root that exists and cannot be bound
/// is indeterminate. Only a root confirmed absent is skipped.
fn canonical_repo_roots(layout: &Layout) -> Option<RepoRoots> {
    use crate::config::model::credentials::{CheckoutAt, PhysicalCheckout};
    let mut raw = vec![
        layout.root.as_std_path().to_path_buf(),
        layout.state_dir.as_std_path().to_path_buf(),
    ];
    // The checkout physically containing the invocation directory (layout.root
    // may come from a configured work tree) and the one containing the layout
    // root, each with every work tree of its repository (main and linked).
    let starts = std::env::current_dir()
        .into_iter()
        .chain(std::iter::once(layout.root.as_std_path().to_path_buf()));
    for start in starts {
        match PhysicalCheckout::discover(&start) {
            CheckoutAt::Absent => {}
            // Indeterminate invocation checkout: no host template.
            CheckoutAt::Unresolved => return None,
            // Indeterminate repository directories: no host template.
            CheckoutAt::Found(checkout) => raw.extend(checkout.repository_dirs()?),
        }
    }
    let mut roots = Vec::new();
    for root in raw {
        match std::fs::canonicalize(&root) {
            Ok(canonical) => roots.push(canonical),
            // A missing directory cannot contain the existing template.
            Err(_) if root_is_absent(&root) => {}
            Err(_) => return None,
        }
    }
    RepoRoots::bind(roots)
}

/// True only when `path` is confirmed absent (its metadata reports `NotFound`). Any other
/// resolution error leaves the root indeterminate.
fn root_is_absent(path: &std::path::Path) -> bool {
    matches!(std::fs::metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// The canonical repository roots. On Unix each root is also held open and its `(dev, ino)`
/// recorded when the roots are classified, so a later change of what a root pathname names
/// cannot change the set the template open compares against.
struct RepoRoots {
    paths: Vec<std::path::PathBuf>,
    #[cfg(unix)]
    held: Vec<(std::fs::File, (u64, u64))>,
}

impl RepoRoots {
    /// `None` (indeterminate) when a root that exists cannot be bound. The invocation and the
    /// layout often find the same checkout, so each canonical root is bound once.
    fn bind(mut paths: Vec<std::path::PathBuf>) -> Option<Self> {
        paths.sort();
        paths.dedup();
        #[cfg(unix)]
        {
            let held = paths
                .iter()
                .map(|path| bind_root(path.as_path()))
                .collect::<Option<Vec<_>>>()?;
            Some(Self { paths, held })
        }
        #[cfg(not(unix))]
        {
            Some(Self { paths })
        }
    }

    /// The bound `(dev, ino)` of every root.
    #[cfg(unix)]
    fn ids(&self) -> Vec<(u64, u64)> {
        self.held.iter().map(|(_, id)| *id).collect()
    }
}

/// Open a canonical root as a directory without following a final link, keep the handle and
/// check that the path still names the held identity.
#[cfg(unix)]
fn bind_root(path: &std::path::Path) -> Option<(std::fs::File, (u64, u64))> {
    use nix::fcntl::{OFlag, open};
    use nix::sys::stat::Mode;
    use std::os::unix::fs::MetadataExt;

    let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_DIRECTORY;
    let dir = std::fs::File::from(open(path, flags, Mode::empty()).ok()?);
    let held = dir.metadata().ok()?;
    let named = std::fs::metadata(path).ok()?;
    let id = (held.dev(), held.ino());
    (id == (named.dev(), named.ino())).then_some((dir, id))
}

/// True when neither the selected path nor any ancestor of it resolves inside
/// a root. Each ancestor is resolved on its own, so a link anywhere on the
/// selected path below a root still counts as inside that root.
fn selected_outside_roots(selected: &std::path::Path, roots: &[std::path::PathBuf]) -> bool {
    let absolute = if selected.is_absolute() {
        selected.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(selected),
            Err(_) => return false,
        }
    };
    absolute.ancestors().all(|ancestor| {
        match std::fs::canonicalize(ancestor) {
            Ok(resolved) => !roots.iter().any(|root| resolved.starts_with(root)),
            // An ancestor of an existing file that cannot be resolved: fail closed.
            Err(_) => false,
        }
    })
}

/// Open a host template without following a final link and check the handle.
fn open_host_template(selected: &std::path::Path, roots: &RepoRoots) -> Option<std::fs::File> {
    #[cfg(not(unix))]
    use crate::config::model::credentials::open_no_follow;
    use crate::config::model::credentials::{handle_final_path, handle_is_regular_file};
    #[cfg(unix)]
    let file = open_unix_host_template(selected, roots)?;
    #[cfg(not(unix))]
    let file = open_no_follow(selected).ok()?;
    handle_is_regular_file(&file).ok()?;
    if let Some(final_path) = handle_final_path(&file)?
        && roots.paths.iter().any(|root| final_path.starts_with(root))
    {
        return None;
    }
    Some(file)
}

/// Open the default config template on Unix and decide trust from the held handles.
///
/// The roots were bound when they were classified (`RepoRoots::bind`): each is held open and
/// its `(dev, ino)` recorded, so a later change of what a root pathname names cannot change
/// the identities compared here. The parent directory is resolved once for its names only;
/// each directory is then opened with `openat` and no-follow flags starting at `/`, and every
/// directory handle is compared with the bound identities. Any open error, an ancestry that
/// cannot be resolved or a match with a root returns `None`, and the caller reads the file as
/// repository configuration.
///
/// Limits: identity, not names, decides (so letter case and a bind mount of a root are
/// covered). Not covered: a bind mount of a directory inside a root, the same-repository rule
/// in `same_repository_as_invocation`, a root confirmed absent when the roots were bound (it is
/// skipped, not bound), the path reads that found the roots, a held directory that is moved to
/// another parent between the walk and the leaf open, and a regular file, or a directory that
/// is not a bound root, renamed into the accepted path before it is opened (it can be opened and
/// keep host trust). A directory on the path replaced by a link or by a bound root while this runs,
/// or an ancestor that allows search but not read, makes the walk refuse; a refused template is
/// still read, as repository configuration.
#[cfg(unix)]
fn open_unix_host_template(selected: &std::path::Path, roots: &RepoRoots) -> Option<std::fs::File> {
    use nix::fcntl::{OFlag, open, openat};
    use nix::sys::stat::Mode;
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;

    fn reaches_root(dir: &std::fs::File, root_ids: &[(u64, u64)]) -> Option<bool> {
        let meta = dir.metadata().ok()?;
        Some(root_ids.contains(&(meta.dev(), meta.ino())))
    }

    // Bound at classification; no root pathname is read here.
    let root_ids = roots.ids();
    let absolute = if selected.is_absolute() {
        selected.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(selected)
    };
    let name = absolute.file_name()?.to_os_string();
    // Names only; this resolution decides nothing.
    let parent = std::fs::canonicalize(absolute.parent()?).ok()?;
    #[cfg(test)]
    open_host_template_hook::run();

    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let mut parts = parent.components();
    if parts.next() != Some(Component::RootDir) {
        return None;
    }
    let mut held = std::fs::File::from(open(std::path::Path::new("/"), flags, Mode::empty()).ok()?);
    if reaches_root(&held, &root_ids)? {
        return None;
    }
    for part in parts {
        let Component::Normal(part) = part else {
            return None;
        };
        held = std::fs::File::from(openat(&held, part, flags, Mode::empty()).ok()?);
        if reaches_root(&held, &root_ids)? {
            return None;
        }
    }
    let leaf = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK;
    Some(std::fs::File::from(
        openat(&held, name.as_os_str(), leaf, Mode::empty()).ok()?,
    ))
}

/// Decode project-local TOML bytes after the caller has admitted and decoded them.
/// The caller selects which finalization is appropriate for that source.
pub(crate) fn parse_project_toml(content: &str) -> Result<(Config, Vec<String>)> {
    let mut unknown: Vec<String> = Vec::new();
    let deserializer =
        toml::Deserializer::parse(content).map_err(|e| ConfigError::ParseFailed { source: e })?;
    let config: Config = serde_ignored::deserialize(deserializer, |path| {
        unknown.push(path.to_string());
    })
    .map_err(|e| ConfigError::ParseFailed { source: e })?;

    unknown.sort();
    unknown.dedup();

    Ok((config, unknown))
}

#[cfg(test)]
fn finalize_config(content: String, unknown: Vec<String>) -> Result<(Config, Vec<String>)> {
    let config: Config =
        toml::from_str(&content).map_err(|e| ConfigError::ParseFailed { source: e })?;
    finalize_loaded(config, unknown, &MachineModels::default())
}

/// The line where reading stopped. The parser's own text is not shown: it can
/// quote the line, and that can hold a key.
fn error_line(content: &str, error: &miette::Report) -> Option<usize> {
    let ConfigError::ParseFailed { source } = error.downcast_ref::<ConfigError>()? else {
        return None;
    };
    let before = content.get(..source.span()?.start)?;
    Some(before.matches('\n').count() + 1)
}

/// Model endpoint URLs named by `config` (before environment resolution).
fn config_model_urls(config: &Config) -> Vec<&str> {
    let model = &config.local_model;
    let mut urls: Vec<&str> = vec![model.base_url.as_str()];
    urls.extend(model.embedding_url.as_deref());
    urls.extend(model.generation_url.as_deref());
    urls.extend(model.ollama_cloud_url.as_deref());
    urls.extend(
        config
            .ask
            .providers
            .priority
            .iter()
            .filter_map(|entry| entry.base_url.as_deref()),
    );
    urls.retain(|url| !url.trim().is_empty());
    urls
}

fn finalize_loaded(
    mut config: Config,
    unknown: Vec<String>,
    machine: &MachineModels,
) -> Result<(Config, Vec<String>)> {
    // Apply environment variable overrides and resolve model settings
    config.local_model = crate::config::model::resolve_local_model_config(&config.local_model);
    // After the environment, so that "off" clears whatever it or the project names.
    machine::apply_machine(&mut config, machine, &|name| std::env::var(name).ok());
    config.bridge = crate::config::model::resolve_bridge_config(&config.bridge);
    validate_local_config(&mut config, true)?;
    Ok((config, unknown))
}

/// Apply shared configuration rules without resolving paths, dotenv or environment.
pub(crate) fn validate_local_config(config: &mut Config, warn_verify_steps: bool) -> Result<()> {
    config.doctor.normalize();

    // Sanitize verify steps: warn and filter invalid ones rather than failing hard
    sanitize_verify_steps(config, warn_verify_steps);

    // 0562: every config source (project, override, USERPROFILE, HOME,
    // built-in) converges here. The floor is additive and in-memory; it runs
    // before validation so user-supplied invalid globs still fail as today.
    crate::config::floor::apply_internal_state_ignore_floor(config);
    validate_config(config)
}

/// Removes invalid verify steps and gives the ordinary loader its existing warnings.
fn sanitize_verify_steps(config: &mut Config, warn_verify_steps: bool) {
    let original_len = config.verify.steps.len();
    if original_len == 0 {
        return;
    }

    config.verify.steps.retain(|step| {
        if step.command.trim().is_empty() {
            if warn_verify_steps {
                warn!(
                    "Skipping verify step with empty command: '{}'",
                    step.description
                );
            }
            false
        } else if step.timeout_secs == Some(0) {
            if warn_verify_steps {
                warn!(
                    "Skipping verify step '{}' with zero timeout (use default_timeout_secs or set > 0)",
                    step.description
                );
            }
            false
        } else {
            true
        }
    });

    let removed = original_len - config.verify.steps.len();
    if warn_verify_steps && removed > 0 {
        warn!("Removed {} invalid verify step(s) from config", removed);
    }
}

/// Doctor-facing findings for config staleness / unknown keys. Sorted, empty
/// when clean. Severity is **warn** / category **migration** (0109).
pub fn doctor_config_findings(layout: &Layout) -> Vec<crate::doctor::finding::DoctorFinding> {
    use crate::doctor::finding::{DoctorCategory, DoctorFinding};

    let mut findings = Vec::new();
    if let Some(problem) = machine::read_machine(layout).problem {
        findings.push(DoctorFinding::warn(
            "machine-config",
            DoctorCategory::Optional,
            format!("{problem}. Answers and embeddings are off until it is fixed."),
        ));
    }

    let path = layout.config_file();
    if !path.exists() {
        return findings;
    }

    // The file as written: the loaded config has the environment in it.
    let old_lines = fs::read_to_string(&path)
        .ok()
        .and_then(|content| parse_project_toml(&content).ok())
        .map(|(config, _)| crate::config::model::old_template_lines(&config.local_model))
        .unwrap_or_default();
    if !old_lines.is_empty() {
        findings.push(DoctorFinding::info(
            "model-template-lines",
            DoctorCategory::Optional,
            format!(
                "The project config has {} as an earlier `ledgerful init` wrote it, so it does not count as your choice. Choose the model servers of this computer with `ledgerful config models`, which wins over it.",
                old_lines.join(" and ")
            ),
        ));
    }

    match load_config_with_unknown_keys(layout) {
        Ok((_cfg, unknown)) if unknown.is_empty() => {}
        Ok((_cfg, unknown)) => {
            let keys = unknown.join(", ");
            findings.push(DoctorFinding::warn(
                "legacy-config",
                DoctorCategory::Migration,
                format!(
                    "unknown or retired config key(s) ignored: {keys}. Review the project config in the Ledgerful state directory or run `ledgerful init` to refresh starter config (unknown keys are never a hard error)."
                ),
            ));
        }
        Err(e) => {
            let reason = load_error_reason(&e);
            findings.push(DoctorFinding::warn(
                "legacy-config",
                DoctorCategory::Migration,
                format!(
                    "Failed to load project config in the Ledgerful state directory ({reason}). Using defaults at runtime; review the project config and rerun ledgerful doctor --json."
                ),
            ));
        }
    }
    findings
}

/// Fixed reason token for a project-config load failure.
///
/// Matches typed [`ConfigError`] variants only; `Display` text is never
/// inspected, so a non-config report that happens to mention "parse" is
/// classified as `other`.
fn load_error_reason(report: &miette::Report) -> &'static str {
    match report.downcast_ref::<ConfigError>() {
        Some(ConfigError::ReadFailed { .. }) => "read",
        Some(ConfigError::ParseFailed { .. }) => "parse",
        Some(ConfigError::ValidationFailed { .. }) => "validation",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8Path;
    use tempfile::tempdir;

    #[test]
    fn test_load_default_config_if_missing() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);

        let config = load_config(&layout).unwrap();
        assert!(!config.core.strict);
    }

    #[test]
    fn test_load_custom_config() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        layout.ensure_state_dir().unwrap();

        let config_path = layout.config_file();
        fs::write(config_path, "[core]\nstrict = true").unwrap();

        let config = load_config(&layout).unwrap();
        assert!(config.core.strict);
    }

    #[test]
    fn test_sanitize_removes_empty_command_step() {
        let mut config = Config::default();
        config.verify.steps.push(crate::config::model::VerifyStep {
            description: "Missing command".to_string(),
            command: "   ".to_string(),
            timeout_secs: Some(60),
            shell: false,
        });
        config.verify.steps.push(crate::config::model::VerifyStep {
            description: "Valid step".to_string(),
            command: "cargo test".to_string(),
            timeout_secs: Some(60),
            shell: false,
        });

        sanitize_verify_steps(&mut config, true);

        assert_eq!(config.verify.steps.len(), 1);
        assert_eq!(config.verify.steps[0].description, "Valid step");
    }

    #[test]
    fn test_sanitize_removes_zero_timeout_step() {
        let mut config = Config::default();
        config.verify.steps.push(crate::config::model::VerifyStep {
            description: "Bad timeout".to_string(),
            command: "cargo test".to_string(),
            timeout_secs: Some(0),
            shell: false,
        });
        config.verify.steps.push(crate::config::model::VerifyStep {
            description: "Good step".to_string(),
            command: "cargo fmt --check".to_string(),
            timeout_secs: Some(60),
            shell: false,
        });

        sanitize_verify_steps(&mut config, true);

        assert_eq!(config.verify.steps.len(), 1);
        assert_eq!(config.verify.steps[0].description, "Good step");
    }

    #[test]
    fn test_sanitize_keeps_valid_steps() {
        let mut config = Config::default();
        config.verify.steps.push(crate::config::model::VerifyStep {
            description: "Run tests".to_string(),
            command: "cargo test".to_string(),
            timeout_secs: Some(60),
            shell: false,
        });
        config.verify.steps.push(crate::config::model::VerifyStep {
            description: "Check formatting".to_string(),
            command: "cargo fmt --check".to_string(),
            timeout_secs: Some(300),
            shell: false,
        });

        sanitize_verify_steps(&mut config, true);

        assert_eq!(config.verify.steps.len(), 2);
    }

    /// DoD-8: unknown keys are reported, not hard-failed.
    #[test]
    fn unknown_keys_collected_without_deny() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        layout.ensure_state_dir().unwrap();
        // Schema-era sections that no longer exist (Design-shaped).
        fs::write(
            layout.config_file(),
            r#"
[core]
strict = true

[retired_section]
totally_unknown_key = true

[core.also_unknown_nested]
x = 1
"#,
        )
        .unwrap();

        let (config, unknown) = load_config_with_unknown_keys(&layout).unwrap();
        assert!(config.core.strict);
        // Parse must succeed (no deny_unknown_fields) and unknown keys surface.
        assert!(
            !unknown.is_empty(),
            "expected unknown keys from retired_section; got {unknown:?}"
        );
        let findings = doctor_config_findings(&layout);
        assert!(
            findings
                .iter()
                .any(|f| f.code == "legacy-config" || f.message.contains("legacy-config")),
            "doctor must name remediation: {findings:?}"
        );
    }

    #[test]
    fn malformed_config_returns_parse_error() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        layout.ensure_state_dir().unwrap();
        fs::write(layout.config_file(), "not = [ valid toml").unwrap();
        assert!(load_config(&layout).is_err());
    }

    #[test]
    fn hotspots_config_load_failure_warns() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        layout.ensure_state_dir().unwrap();
        fs::write(layout.config_file(), "not = [ valid toml").unwrap();
        assert!(load_config(&layout).is_err());
        let config = load_config_or_default_warn(&layout);
        assert_eq!(
            config.hotspots.history_budget_secs,
            Config::default().hotspots.history_budget_secs
        );
        assert!(
            CONFIG_LOAD_WARN.contains("config load"),
            "warn string must stay greppable: {CONFIG_LOAD_WARN}"
        );
    }

    fn project_layout(contents: Option<&str>) -> (tempfile::TempDir, Layout) {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        layout.ensure_state_dir().unwrap();
        if let Some(contents) = contents {
            fs::write(layout.config_file(), contents).unwrap();
        }
        (tmp, layout)
    }

    fn legacy_message(layout: &Layout) -> String {
        let findings = doctor_config_findings(layout);
        assert_eq!(
            findings.len(),
            1,
            "expected one legacy-config: {findings:?}"
        );
        findings[0].message.clone()
    }

    #[test]
    fn doctor_names_only_the_lines_an_earlier_init_wrote() {
        let [completion, embedding] = crate::config::model::LEGACY_TEMPLATE_URLS;
        let (_tmp, layout) = project_layout(Some(&format!(
            "[local_model]\nbase_url = \"{completion}\"\nembedding_url = \"{embedding}\"\n"
        )));
        let message = legacy_message(&layout);
        assert!(
            message.contains("local_model.base_url and local_model.embedding_url"),
            "{message}"
        );
        assert!(!message.contains(completion), "{message}");

        // The template never wrote these: they are the user's own.
        let (_tmp, layout) = project_layout(Some(&format!(
            "[local_model]\nbase_url = \"{embedding}\"\ngeneration_url = \"{completion}\"\n"
        )));
        assert!(doctor_config_findings(&layout).is_empty());
    }

    #[test]
    fn legacy_config_load_failure_messages_are_exact_per_reason() {
        let (_parse_tmp, parse_layout) = project_layout(Some("not = [ valid toml"));
        assert_eq!(
            legacy_message(&parse_layout),
            "Failed to load project config in the Ledgerful state directory (parse). Using defaults at runtime; review the project config and rerun ledgerful doctor --json."
        );

        let (_read_tmp, read_layout) = project_layout(None);
        fs::create_dir(read_layout.config_file()).unwrap();
        assert_eq!(
            legacy_message(&read_layout),
            "Failed to load project config in the Ledgerful state directory (read). Using defaults at runtime; review the project config and rerun ledgerful doctor --json."
        );

        let (_val_tmp, val_layout) = project_layout(Some("[watch]\ndebounce_ms = 0\n"));
        assert_eq!(
            legacy_message(&val_layout),
            "Failed to load project config in the Ledgerful state directory (validation). Using defaults at runtime; review the project config and rerun ledgerful doctor --json."
        );
    }

    #[test]
    fn legacy_config_reason_uses_typed_downcast_not_display_text() {
        // Typed variants map to their tokens.
        let read = miette::Report::new(ConfigError::ReadFailed {
            path: "p".to_string(),
            source: std::io::Error::other("x"),
        });
        assert_eq!(load_error_reason(&read), "read");
        let parse = miette::Report::new(ConfigError::ParseFailed {
            source: toml::from_str::<toml::Table>("x = [").unwrap_err(),
        });
        assert_eq!(load_error_reason(&parse), "parse");
        let validation = miette::Report::new(ConfigError::ValidationFailed {
            reason: "r".to_string(),
        });
        assert_eq!(load_error_reason(&validation), "validation");
        // A non-ConfigError whose text mentions parse/read is `other`.
        let misleading = miette::miette!("parse failed while read of a file");
        assert_eq!(load_error_reason(&misleading), "other");
    }

    #[test]
    fn legacy_config_unknown_keys_symbolic_source() {
        let (tmp, layout) = project_layout(Some("[core]\nstrict = false\nzz_unknown_marker = 1\n"));
        let message = legacy_message(&layout);
        assert!(
            message.contains("zz_unknown_marker"),
            "legacy key semantics retained: {message}"
        );
        assert!(
            message.contains("project config in the Ledgerful state directory"),
            "symbolic source: {message}"
        );
        let resolved = tmp.path().to_string_lossy().into_owned();
        assert!(
            !message.contains(&resolved),
            "resolved path leaked: {message}"
        );
    }

    fn floor_entries() -> Vec<String> {
        crate::config::floor::internal_state_ignore_entries().to_vec()
    }

    #[test]
    fn stale_template_list_gets_internal_state_floor() {
        let (config, unknown) = finalize_config(
            "[watch]\nignore_patterns = [\"target\", \"dist/**\"]\n".to_string(),
            Vec::new(),
        )
        .expect("stale template parses");
        assert!(unknown.is_empty());
        let patterns = config.watch.ignore_patterns;
        assert_eq!(&patterns[..2], ["target", "dist/**"]);
        assert_eq!(&patterns[2..], floor_entries().as_slice());
    }

    #[test]
    fn stale_project_config_list_gets_internal_state_floor() {
        let (_tmp, layout) = project_layout(Some("[watch]\nignore_patterns = [\"target\"]\n"));
        let config = load_config(&layout).expect("project config loads");
        let patterns = config.watch.ignore_patterns;
        assert_eq!(patterns[0], "target");
        assert_eq!(&patterns[1..], floor_entries().as_slice());
    }

    #[test]
    fn shared_worktree_project_config_gets_internal_state_floor() {
        let tmp = tempdir().unwrap();
        let base = Utf8Path::from_path(tmp.path()).unwrap();
        let work_root = base.join("worktree");
        let shared_state = base.join("main-state");
        fs::create_dir_all(&work_root).unwrap();
        fs::create_dir_all(&shared_state).unwrap();
        fs::write(
            shared_state.join("config.toml"),
            "[watch]\nignore_patterns = [\"target\"]\n",
        )
        .unwrap();

        let layout = Layout::from_roots(&work_root, &shared_state);
        let config = load_config(&layout).expect("shared project config loads");
        let patterns = config.watch.ignore_patterns;
        assert_eq!(patterns[0], "target");
        assert_eq!(&patterns[1..], floor_entries().as_slice());
    }

    #[test]
    fn empty_watch_ignore_list_gets_internal_state_floor() {
        let (config, _) =
            finalize_config("[watch]\nignore_patterns = []\n".to_string(), Vec::new())
                .expect("empty list parses");
        assert_eq!(config.watch.ignore_patterns, floor_entries());
    }

    #[test]
    fn builtin_default_ignore_list_is_not_reordered() {
        use crate::config::defaults::DEFAULT_CONFIG;

        let parsed: Config = toml::from_str(DEFAULT_CONFIG).expect("built-in TOML");
        let builtin = parsed.watch.ignore_patterns;
        assert_eq!(builtin.len(), 16);

        let (config, _) =
            finalize_config(DEFAULT_CONFIG.to_string(), Vec::new()).expect("built-in");
        assert_eq!(&config.watch.ignore_patterns[..16], builtin.as_slice());
        assert_eq!(
            config.watch.ignore_patterns,
            Config::default().watch.ignore_patterns,
            "the floored built-in equals the serde field default"
        );
    }

    #[test]
    fn malformed_template_content_still_returns_parse_error() {
        let error = finalize_config("not = [ valid".to_string(), Vec::new())
            .expect_err("malformed content must fail");
        assert!(
            matches!(
                error.downcast_ref::<ConfigError>(),
                Some(ConfigError::ParseFailed { .. })
            ),
            "{error:?}"
        );
    }

    /// 0776: the line is named, its text is not.
    #[test]
    fn a_settings_error_has_a_line_and_no_text_of_the_file() {
        for (content, line) in [
            (
                "[ask]\n\n[[ask.providers.priority]]\nbackend = \"sk-secret\"\n",
                4,
            ),
            ("[ask]\nbroken sk-secret\n", 2),
        ] {
            let tmp = tempfile::tempdir().expect("tempdir");
            let root = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path");
            let layout = crate::state::layout::Layout::new(root);
            std::fs::create_dir_all(layout.config_file().parent().expect("parent"))
                .expect("state dir");
            std::fs::write(layout.config_file(), content).expect("write config");
            let error = super::load_config_and_host_urls(&layout, &Default::default())
                .expect_err("the file is broken")
                .to_string();
            assert!(error.contains(&format!(", line {line}:")), "{error}");
            assert!(!error.contains("sk-secret"), "{error}");
        }
    }

    #[test]
    fn invalid_glob_still_fails_validation_after_floor() {
        let error = finalize_config(
            "[watch]\nignore_patterns = [\"[\"]\n".to_string(),
            Vec::new(),
        )
        .expect_err("an invalid user glob must still fail");
        assert!(
            matches!(
                error.downcast_ref::<ConfigError>(),
                Some(ConfigError::ValidationFailed { .. })
            ),
            "floor must not mask a user error: {error:?}"
        );
    }
}

/// Test-only hook: runs once between the name resolution and the first open of the next
/// default config template open on this thread.
#[cfg(all(test, unix))]
pub(crate) mod open_host_template_hook {
    use std::cell::RefCell;

    thread_local! {
        static HOOK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    /// Run `hook` once, between name resolution and the first open of the next template open
    /// on this thread.
    pub(crate) fn set(hook: impl FnOnce() + 'static) {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    pub(super) fn run() {
        if let Some(hook) = HOOK.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
    }
}

#[cfg(all(test, unix))]
mod host_template_open_tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tempfile::TempDir;

    /// `T/host/cfg.toml` ("host"), `T/repo/cfg.toml` and `T/repo/conf/cfg.toml` ("repo"); the
    /// only root is `T/repo`.
    fn fixture() -> (TempDir, PathBuf, Vec<PathBuf>) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let t = tmp.path().canonicalize().expect("canonical temp");
        std::fs::create_dir_all(t.join("host")).expect("mkdir host");
        std::fs::create_dir_all(t.join("repo").join("conf")).expect("mkdir repo/conf");
        std::fs::write(t.join("host").join("cfg.toml"), "host").expect("write host");
        std::fs::write(t.join("repo").join("cfg.toml"), "repo").expect("write repo");
        std::fs::write(t.join("repo").join("conf").join("cfg.toml"), "repo").expect("write conf");
        let roots = vec![t.join("repo")];
        (tmp, t, roots)
    }

    /// The one call every helper-level test makes.
    fn open_with(selected: &Path, roots: &[PathBuf]) -> Option<std::fs::File> {
        let bound = RepoRoots::bind(roots.to_vec())?;
        open_host_template(selected, &bound)
    }

    fn read(mut file: std::fs::File) -> String {
        let mut text = String::new();
        file.read_to_string(&mut text).expect("read template");
        text
    }

    /// Install `swap` as the hook and return a flag that proves it ran.
    fn hook(swap: impl FnOnce() + 'static) -> Arc<AtomicBool> {
        let ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        open_host_template_hook::set(move || {
            swap();
            flag.store(true, Ordering::SeqCst);
        });
        ran
    }

    #[test]
    fn open_host_template_refuses_a_parent_replaced_by_a_link_into_the_repository() {
        let (_tmp, t, roots) = fixture();
        let selected = t.join("host").join("cfg.toml");
        let base = t.clone();
        let ran = hook(move || {
            std::fs::rename(base.join("host"), base.join("host.aside")).expect("move host aside");
            symlink(base.join("repo").join("conf"), base.join("host")).expect("link host");
        });
        let opened = open_with(&selected, &roots);
        assert!(ran.load(Ordering::SeqCst), "the swap hook did not run");
        assert!(
            opened.is_none(),
            "a template reached through a parent replaced by a link into the repository was accepted"
        );
    }

    #[test]
    fn open_host_template_refuses_a_parent_replaced_by_a_repository_directory() {
        let (_tmp, t, roots) = fixture();
        let selected = t.join("host").join("cfg.toml");
        let base = t.clone();
        let ran = hook(move || {
            std::fs::rename(base.join("host"), base.join("host.aside")).expect("move host aside");
            std::fs::rename(base.join("repo"), base.join("host")).expect("move repo to host");
        });
        let opened = open_with(&selected, &roots);
        assert!(ran.load(Ordering::SeqCst), "the swap hook did not run");
        assert!(
            opened.is_none(),
            "a template reached through a repository root directory was accepted"
        );
    }

    #[test]
    fn open_host_template_accepts_a_template_outside_the_roots() {
        let (_tmp, t, roots) = fixture();
        let opened = open_with(&t.join("host").join("cfg.toml"), &roots).expect("host template");
        assert_eq!(read(opened), "host");
    }

    #[test]
    fn open_host_template_accepts_a_template_below_a_linked_ancestor() {
        let (_tmp, t, roots) = fixture();
        std::fs::create_dir_all(t.join("real").join("host")).expect("mkdir real/host");
        std::fs::write(t.join("real").join("host").join("cfg.toml"), "host").expect("write");
        symlink(t.join("real"), t.join("alias")).expect("link alias");
        let selected = t.join("alias").join("host").join("cfg.toml");
        let opened = open_with(&selected, &roots).expect("template below a linked ancestor");
        assert_eq!(read(opened), "host");
    }

    #[test]
    fn open_host_template_refuses_a_final_link() {
        let (_tmp, t, roots) = fixture();
        symlink(
            t.join("host").join("cfg.toml"),
            t.join("host").join("final"),
        )
        .expect("link");
        assert!(open_with(&t.join("host").join("final"), &roots).is_none());
    }

    #[test]
    fn open_host_template_refuses_a_missing_path() {
        let (_tmp, t, roots) = fixture();
        assert!(open_with(&t.join("host").join("absent.toml"), &roots).is_none());
    }

    #[test]
    fn open_host_template_refuses_a_directory() {
        let (_tmp, t, roots) = fixture();
        assert!(open_with(&t.join("host"), &roots).is_none());
    }

    #[test]
    fn open_host_template_refuses_an_unresolvable_ancestry() {
        let (_tmp, t, roots) = fixture();
        assert!(
            !t.join("nodir").exists(),
            "precondition: the parent must not exist"
        );
        assert!(open_with(&t.join("nodir").join("cfg.toml"), &roots).is_none());
    }

    #[test]
    fn open_host_template_refuses_a_root_replaced_after_classification() {
        let (_tmp, t, roots) = fixture();
        let bound = RepoRoots::bind(roots).expect("bind");
        std::fs::rename(t.join("repo"), t.join("repo.moved")).expect("move repo aside");
        std::fs::create_dir(t.join("repo")).expect("new empty repo dir");
        std::fs::rename(t.join("host"), t.join("host.aside")).expect("move host aside");
        std::fs::rename(t.join("repo.moved"), t.join("host")).expect("move repo to host");
        let selected = t.join("host").join("cfg.toml");
        assert_eq!(
            std::fs::read_to_string(&selected).expect("read moved template"),
            "repo",
            "precondition: the original repository now sits at the template's parent name"
        );
        assert!(
            open_host_template(&selected, &bound).is_none(),
            "a template in a root replaced after classification was accepted"
        );
    }

    #[test]
    fn open_host_template_refuses_an_indeterminate_root() {
        let (_tmp, t, roots) = fixture();
        assert!(
            RepoRoots::bind(roots).is_some(),
            "a directory root must bind"
        );
        assert!(
            RepoRoots::bind(vec![t.join("host").join("cfg.toml")]).is_none(),
            "a regular file was bound as a root directory"
        );
    }

    #[test]
    fn open_host_template_binds_each_repository_root_once() {
        let (_tmp, t, _roots) = fixture();
        let repo = t.join("repo");
        let conf = repo.join("conf");
        // One checkout found twice (invocation and layout) plus a nested root.
        let bound = RepoRoots::bind(vec![repo.clone(), conf.clone(), repo.clone(), repo.clone()])
            .expect("bind roots");
        assert_eq!(bound.held.len(), 2, "one held handle per distinct root");
        assert_eq!(bound.paths.len(), 2, "one path per distinct root");
        let mut ids = bound.ids();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 2, "the held handles name distinct directories");
        assert!(open_host_template(&repo.join("cfg.toml"), &bound).is_none());
        assert!(open_host_template(&conf.join("cfg.toml"), &bound).is_none());
        let host = open_host_template(&t.join("host").join("cfg.toml"), &bound)
            .expect("a template outside the roots stays host-controlled");
        assert_eq!(read(host), "host");
    }
}
