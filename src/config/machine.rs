//! The model choice of this machine: `machine.toml` in the user config
//! directory, apart for answers and for embeddings. It applies to every
//! project on the machine. Keys never go into this file.

use crate::config::model::credentials::{CheckoutAt, PhysicalCheckout, http_origin};
use crate::config::model::{Config, GeminiConfig, LocalModelConfig, Provider};
use crate::state::layout::Layout;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const MACHINE_FILE: &str = "machine.toml";
const MAX_MACHINE_FILE_BYTES: u64 = 64 * 1024;
/// Where Ollama Cloud answers when neither the project nor the environment
/// names a URL.
const OLLAMA_CLOUD_DEFAULT_URL: &str = "https://ollama.com/api";

/// How one side (answers or embeddings) is served on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum ModelUse {
    Off,
    Local,
    Cloud,
}

impl ModelUse {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Local => "local",
            Self::Cloud => "cloud",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSide {
    #[serde(rename = "use")]
    pub mode: ModelUse,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Cloud answers only: `gemini`, `openrouter` or `ollama_cloud`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Local embeddings only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<usize>,
    /// Answers only: asked when the choice above did not answer (0751).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<BackupSide>,
}

/// `[answers.backup]`: the other kind of the default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupSide {
    #[serde(rename = "use")]
    pub mode: ModelUse,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

impl BackupSide {
    pub fn new(mode: ModelUse) -> Self {
        Self {
            mode,
            url: None,
            model: None,
            provider: None,
        }
    }
}

impl ModelSide {
    pub fn new(mode: ModelUse) -> Self {
        Self {
            mode,
            url: None,
            model: None,
            provider: None,
            dimensions: None,
            backup: None,
        }
    }
}

/// What the file says. A missing section leaves that side to the project and
/// the environment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineModels {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<ModelSide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embeddings: Option<ModelSide>,
}

/// The answers choice as the egress policy sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswersMode {
    Off,
    Local,
    Cloud {
        provider: Provider,
        model: Option<String>,
    },
    /// `Local`, with a cloud backup.
    LocalThenCloud {
        provider: Provider,
        model: Option<String>,
    },
    /// `Cloud`, with a local backup.
    CloudThenLocal {
        provider: Provider,
        model: Option<String>,
    },
}

impl AnswersMode {
    /// The default alone, which is all the policy sees.
    pub(crate) fn primary(self) -> Self {
        match self {
            Self::LocalThenCloud { .. } => Self::Local,
            Self::CloudThenLocal { provider, model } => Self::Cloud { provider, model },
            mode => mode,
        }
    }

    /// The backup alone.
    pub(crate) fn backup(&self) -> Option<Self> {
        match self {
            Self::LocalThenCloud { provider, model } => Some(Self::Cloud {
                provider: *provider,
                model: model.clone(),
            }),
            Self::CloudThenLocal { .. } => Some(Self::Local),
            _ => None,
        }
    }

    /// The mode once the command line named a cloud `provider`.
    pub(crate) fn with_explicit(self, explicit: Option<Provider>) -> Self {
        match (explicit, self) {
            (None, mode) => mode,
            (
                Some(named),
                Self::Cloud { provider, model } | Self::CloudThenLocal { provider, model },
            ) if named == provider => Self::Cloud { provider, model },
            (Some(provider), _) => Self::Cloud {
                provider,
                model: None,
            },
        }
    }
}

fn parse_cloud_provider(name: &str) -> Result<Provider, String> {
    match Provider::from_str_fail_fast(name, MACHINE_FILE)? {
        Provider::Local => {
            Err("a cloud provider is gemini, openrouter or ollama_cloud".to_string())
        }
        provider => Ok(provider),
    }
}

fn filled(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

fn check_local_url(url: Option<&str>, name: &str) -> Result<(), String> {
    let Some(url) = filled(url) else {
        return Err(format!("{name}: use = \"local\" needs a url"));
    };
    if http_origin(&url).is_none() {
        return Err(format!("{name}: url must be an http or https address"));
    }
    Ok(())
}

impl MachineModels {
    fn all_off() -> Self {
        Self {
            answers: Some(ModelSide::new(ModelUse::Off)),
            embeddings: Some(ModelSide::new(ModelUse::Off)),
        }
    }

    /// The rules of the file. The error names the section, never a value.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(side) = &self.answers {
            if side.dimensions.is_some() {
                return Err("answers: dimensions belongs to embeddings".to_string());
            }
            match side.mode {
                ModelUse::Off => {}
                ModelUse::Local => {
                    check_local_url(side.url.as_deref(), "answers")?;
                    if side.provider.is_some() {
                        return Err("answers: provider belongs to use = \"cloud\"".to_string());
                    }
                }
                ModelUse::Cloud => {
                    if side.url.is_some() {
                        return Err("answers: use = \"cloud\" takes no url".to_string());
                    }
                    let Some(provider) = &side.provider else {
                        return Err("answers: use = \"cloud\" needs a provider".to_string());
                    };
                    parse_cloud_provider(provider)
                        .map_err(|_| "answers: unknown cloud provider".to_string())?;
                }
            }
            if let Some(backup) = &side.backup {
                match (side.mode, backup.mode) {
                    (ModelUse::Local, ModelUse::Cloud) => {
                        if backup.url.is_some() {
                            return Err("answers.backup: use = \"cloud\" takes no url".to_string());
                        }
                        let Some(provider) = &backup.provider else {
                            return Err(
                                "answers.backup: use = \"cloud\" needs a provider".to_string()
                            );
                        };
                        parse_cloud_provider(provider)
                            .map_err(|_| "answers.backup: unknown cloud provider".to_string())?;
                    }
                    (ModelUse::Cloud, ModelUse::Local) => {
                        check_local_url(backup.url.as_deref(), "answers.backup")?;
                        if backup.provider.is_some() {
                            return Err(
                                "answers.backup: provider belongs to use = \"cloud\"".to_string()
                            );
                        }
                    }
                    (ModelUse::Off, _) => {
                        return Err("answers: use = \"off\" takes no backup".to_string());
                    }
                    _ => {
                        return Err(
                            "answers.backup: the backup is the other kind, local or cloud"
                                .to_string(),
                        );
                    }
                }
            }
        }
        if let Some(side) = &self.embeddings {
            if side.mode == ModelUse::Cloud {
                return Err("embeddings: cloud embeddings are not implemented".to_string());
            }
            if side.provider.is_some() {
                return Err("embeddings: provider is not supported".to_string());
            }
            if side.backup.is_some() {
                return Err(
                    "embeddings: no backup, vectors of two models cannot be compared".to_string(),
                );
            }
            if side.mode == ModelUse::Local {
                check_local_url(side.url.as_deref(), "embeddings")?;
            }
        }
        Ok(())
    }

    pub fn answers_mode(&self) -> Option<AnswersMode> {
        let side = self.answers.as_ref()?;
        let primary = match side.mode {
            ModelUse::Off => AnswersMode::Off,
            ModelUse::Local => AnswersMode::Local,
            ModelUse::Cloud => match side
                .provider
                .as_deref()
                .map(parse_cloud_provider)
                .and_then(Result::ok)
            {
                Some(provider) => AnswersMode::Cloud {
                    provider,
                    model: filled(side.model.as_deref()),
                },
                // Refused by `validate`; nothing is allowed.
                None => AnswersMode::Off,
            },
        };
        let Some(backup) = &side.backup else {
            return Some(primary);
        };
        Some(match (primary, backup.mode) {
            (AnswersMode::Local, ModelUse::Cloud) => match backup
                .provider
                .as_deref()
                .map(parse_cloud_provider)
                .and_then(Result::ok)
            {
                Some(provider) => AnswersMode::LocalThenCloud {
                    provider,
                    model: filled(backup.model.as_deref()),
                },
                None => AnswersMode::Local,
            },
            (AnswersMode::Cloud { provider, model }, ModelUse::Local) => {
                AnswersMode::CloudThenLocal { provider, model }
            }
            (primary, _) => primary,
        })
    }

    /// The URLs written in the file, for the host-named origins.
    pub(crate) fn host_urls(&self) -> Vec<String> {
        let backup = self
            .answers
            .as_ref()
            .and_then(|side| side.backup.as_ref())
            .filter(|backup| backup.mode == ModelUse::Local)
            .and_then(|backup| filled(backup.url.as_deref()));
        [&self.answers, &self.embeddings]
            .into_iter()
            .flatten()
            .filter(|side| side.mode == ModelUse::Local)
            .filter_map(|side| filled(side.url.as_deref()))
            .chain(backup)
            .collect()
    }
}

/// The machine file as read. With a `problem`, both sides are off.
#[derive(Debug, Clone, Default)]
pub struct MachineFile {
    pub models: MachineModels,
    pub problem: Option<String>,
    /// The file is in a place a repository could write, or is not a plain file.
    pub refused: bool,
}

impl MachineFile {
    fn broken(path: &Path, reason: &str, refused: bool) -> Self {
        let problem = format!("Machine model file {} {reason}", path.display());
        tracing::debug!("{problem}");
        Self {
            models: MachineModels::all_off(),
            problem: Some(problem),
            refused,
        }
    }
}

/// The directory of `machine.toml`, `None` when there is no home directory.
pub fn machine_dir() -> Option<PathBuf> {
    // Unit tests never read the real machine file.
    #[cfg(test)]
    if !crate::state::rollup::config_home_is_overridden() {
        return None;
    }
    crate::state::rollup::user_config_dir().ok()
}

/// A layout for the trust check. A directory that only holds the user config
/// directory (the home directory) and is no checkout is not a repository.
fn trust_layout(layout: &Layout, dir: &Path) -> Layout {
    let holds_config_dir = dir
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .zip(layout.root.as_std_path().canonicalize().ok())
        .is_some_and(|(parent, root)| parent == root);
    if holds_config_dir
        && matches!(
            PhysicalCheckout::discover(layout.root.as_std_path()),
            CheckoutAt::Absent
        )
    {
        // Never created: an absent root contains nothing.
        return Layout::new(layout.root.join("ledgerful-no-project"));
    }
    layout.clone()
}

/// Read this machine's file under the host-controlled file rule of the default
/// config template. No file: nothing is chosen.
pub fn read_machine(layout: &Layout) -> MachineFile {
    let Some(dir) = machine_dir() else {
        return MachineFile::default();
    };
    let path = dir.join(MACHINE_FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return MachineFile::default(),
        Err(_) => return MachineFile::broken(&path, "cannot be read", false),
    }
    let Some(file) = crate::config::load::open_host_controlled(&path, &trust_layout(layout, &dir))
    else {
        return MachineFile::broken(
            &path,
            "is refused (a link, not a regular file, or inside the repository you are working in; \
             a home directory under Git counts for every folder in it that is no repository of its own). \
             Keep it as a plain file outside that repository (LEDGERFUL_CONFIG_HOME names another config directory)",
            true,
        );
    };
    let mut content = String::new();
    if file
        .take(MAX_MACHINE_FILE_BYTES + 1)
        .read_to_string(&mut content)
        .is_err()
    {
        return MachineFile::broken(&path, "cannot be read", false);
    }
    if content.len() as u64 > MAX_MACHINE_FILE_BYTES {
        return MachineFile::broken(&path, "is too large", false);
    }
    let Ok(models) = toml::from_str::<MachineModels>(&content) else {
        return MachineFile::broken(&path, "is not valid", false);
    };
    // A crash can leave an empty file: it must not lift a choice made before.
    if models == MachineModels::default() {
        return MachineFile::broken(&path, "is empty", false);
    }
    match models.validate() {
        Ok(()) => MachineFile {
            models,
            problem: None,
            refused: false,
        },
        Err(reason) => MachineFile::broken(&path, &format!("is not valid: {reason}"), false),
    }
}

/// Write `models` to the machine file in one rename. Refuses a place that
/// [`read_machine`] would refuse.
pub fn write_machine(layout: &Layout, models: &MachineModels) -> Result<PathBuf, String> {
    models.validate()?;
    let dir = crate::state::rollup::user_config_dir().map_err(|e| e.to_string())?;
    let path = dir.join(MACHINE_FILE);
    let text = toml::to_string_pretty(models).map_err(|e| e.to_string())?;
    let failed = |e: std::io::Error| format!("could not write {}: {e}", path.display());
    // The folders this call makes, so that a refusal leaves none behind.
    let made: Vec<&Path> = dir
        .ancestors()
        .take_while(|folder| {
            !folder.as_os_str().is_empty()
                && matches!(std::fs::symlink_metadata(folder),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        })
        .collect();
    std::fs::create_dir_all(&dir).map_err(failed)?;
    if std::fs::symlink_metadata(&path).is_ok_and(|meta| !meta.is_file()) {
        return Err(format!(
            "{} is a link or not a regular file; remove it first",
            path.display()
        ));
    }
    let temp = dir.join(format!("{MACHINE_FILE}.{}.tmp", std::process::id()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        });
    let result = written.map_err(failed).and_then(|()| {
        if crate::config::load::open_host_controlled(&temp, &trust_layout(layout, &dir)).is_none() {
            return Err(format!(
                "{} is inside a repository; the machine file must be outside (see LEDGERFUL_CONFIG_HOME)",
                dir.display()
            ));
        }
        std::fs::rename(&temp, &path).map_err(failed)
    });
    if result.is_err() {
        // Best effort: the temporary file is ours.
        let _ = std::fs::remove_file(&temp);
        // Deepest first; `remove_dir` leaves a folder that is not empty.
        for folder in &made {
            let _ = std::fs::remove_dir(folder);
        }
    }
    result.map(|()| path)
}

/// Apply the machine's choice to a config already resolved against the
/// environment. Order per value: environment, machine, what was resolved. A
/// side that is off has no URL and no model afterwards, whatever named one.
pub fn apply_machine(
    config: &mut Config,
    models: &MachineModels,
    env: &dyn Fn(&str) -> Option<String>,
) {
    if models.answers.is_none() && models.embeddings.is_none() {
        return;
    }
    let var = |name: &str| filled(env(name).as_deref());
    let model = &mut config.local_model;

    // `base_url` serves both sides: split it, then drop it.
    let base = std::mem::take(&mut model.base_url);
    model.rerank_model.clear();
    if !base.is_empty() {
        if models.answers.is_none() && model.generation_url.is_none() {
            model.generation_url = Some(base.clone());
        }
        if models.embeddings.is_none() && model.embedding_url.is_none() {
            model.embedding_url = Some(base);
        }
    }

    if let Some(side) = &models.answers {
        // The machine's choice replaces a project's provider list.
        config.ask.providers.priority.clear();
        let chosen = filled(side.model.as_deref());
        match side.mode {
            ModelUse::Off => {
                model.generation_url = None;
                model.generation_model.clear();
            }
            ModelUse::Local => {
                model.generation_url = var("LEDGERFUL_LOCAL_GENERATION_URL")
                    .or_else(|| var("LEDGERFUL_LOCAL_MODEL_URL"))
                    .or_else(|| filled(side.url.as_deref()));
                if let Some(name) = var("LEDGERFUL_GENERATION_MODEL").or(chosen) {
                    model.generation_model = name;
                }
            }
            ModelUse::Cloud => {
                match side.backup.as_ref().filter(|b| b.mode == ModelUse::Local) {
                    // The local backup stays in the config; the policy keeps
                    // the default request away from it.
                    Some(backup) => {
                        model.generation_url = var("LEDGERFUL_LOCAL_GENERATION_URL")
                            .or_else(|| var("LEDGERFUL_LOCAL_MODEL_URL"))
                            .or_else(|| filled(backup.url.as_deref()));
                        if let Some(name) = var("LEDGERFUL_GENERATION_MODEL")
                            .or_else(|| filled(backup.model.as_deref()))
                        {
                            model.generation_model = name;
                        }
                    }
                    None => {
                        model.generation_url = None;
                        model.generation_model.clear();
                    }
                }
                apply_cloud(
                    model,
                    &mut config.gemini,
                    side.provider.as_deref(),
                    chosen,
                    env,
                );
            }
        }
        if side.mode == ModelUse::Local
            && let Some(backup) = side.backup.as_ref().filter(|b| b.mode == ModelUse::Cloud)
        {
            apply_cloud(
                model,
                &mut config.gemini,
                backup.provider.as_deref(),
                filled(backup.model.as_deref()),
                env,
            );
        }
    }

    if let Some(side) = &models.embeddings {
        match side.mode {
            ModelUse::Off | ModelUse::Cloud => {
                model.embedding_url = None;
                model.embedding_model.clear();
                model.dimensions = 0;
            }
            ModelUse::Local => {
                model.embedding_url = var("LEDGERFUL_LOCAL_EMBEDDING_URL")
                    .or_else(|| var("LEDGERFUL_LOCAL_MODEL_URL"))
                    .or_else(|| filled(side.url.as_deref()));
                if let Some(name) =
                    var("LEDGERFUL_EMBEDDING_MODEL").or_else(|| filled(side.model.as_deref()))
                {
                    model.embedding_model = name;
                }
                if let Some(dimensions) = var("LEDGERFUL_EMBEDDING_DIMENSIONS")
                    .and_then(|v| v.parse().ok())
                    .or(side.dimensions)
                {
                    model.dimensions = dimensions;
                }
            }
        }
    }
}

/// The settings of the cloud provider the machine names.
fn apply_cloud(
    model: &mut LocalModelConfig,
    gemini: &mut GeminiConfig,
    provider: Option<&str>,
    chosen: Option<String>,
    env: &dyn Fn(&str) -> Option<String>,
) {
    match provider.map(parse_cloud_provider).and_then(Result::ok) {
        Some(Provider::OllamaCloud) => {
            if let Some(name) = filled(env("OLLAMA_CLOUD_MODEL").as_deref()).or(chosen) {
                model.ollama_cloud_model = Some(name);
            }
            if model.ollama_cloud_url.is_none() {
                model.ollama_cloud_url = Some(OLLAMA_CLOUD_DEFAULT_URL.to_string());
            }
        }
        Some(Provider::Gemini) => {
            if let Some(name) = chosen {
                gemini.model = Some(name.clone());
                gemini.fast_model = Some(name.clone());
                gemini.deep_model = Some(name);
            }
        }
        // OpenRouter takes its model where the arm is resolved.
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "http://127.0.0.1:9000";

    fn side(mode: ModelUse, url: Option<&str>) -> ModelSide {
        ModelSide {
            url: url.map(str::to_string),
            ..ModelSide::new(mode)
        }
    }

    fn project(base: &str) -> Config {
        let mut config = Config::default();
        config.local_model.base_url = base.to_string();
        config.local_model.generation_model = "project-model".to_string();
        config.local_model.embedding_model = "project-embed".to_string();
        config
    }

    #[test]
    fn machine_values_split_base_url_when_one_side_is_chosen() {
        let mut config = project("http://127.0.0.1:9001");
        let models = MachineModels {
            answers: Some(side(ModelUse::Local, Some(URL))),
            embeddings: None,
        };
        apply_machine(&mut config, &models, &|_| None);
        assert_eq!(config.local_model.base_url, "");
        assert_eq!(config.local_model.generation_url.as_deref(), Some(URL));
        assert_eq!(
            config.local_model.embedding_url.as_deref(),
            Some("http://127.0.0.1:9001")
        );
        assert_eq!(config.local_model.generation_model, "project-model");
    }

    #[test]
    fn environment_fills_values_but_does_not_lift_off() {
        let env = |name: &str| {
            name.ends_with("_URL")
                .then(|| "http://127.0.0.1:9002".to_string())
        };
        let mut config = project("http://127.0.0.1:9002");
        config.local_model.generation_url = Some("http://127.0.0.1:9002".to_string());
        let off = MachineModels::all_off();
        apply_machine(&mut config, &off, &env);
        assert_eq!(config.local_model.base_url, "");
        assert_eq!(config.local_model.generation_url, None);
        assert_eq!(config.local_model.embedding_url, None);
        assert_eq!(config.local_model.generation_model, "");
        assert_eq!(config.local_model.embedding_model, "");

        let mut config = project("");
        let local = MachineModels {
            answers: Some(side(ModelUse::Local, Some(URL))),
            embeddings: Some(side(ModelUse::Off, None)),
        };
        apply_machine(&mut config, &local, &env);
        assert_eq!(
            config.local_model.generation_url.as_deref(),
            Some("http://127.0.0.1:9002"),
            "environment above machine"
        );
        assert_eq!(config.local_model.embedding_url, None);
    }

    #[test]
    fn invalid_files_are_named() {
        for models in [
            MachineModels {
                answers: Some(side(ModelUse::Local, None)),
                embeddings: None,
            },
            MachineModels {
                answers: Some(ModelSide {
                    provider: Some("gemini".to_string()),
                    ..side(ModelUse::Cloud, Some(URL))
                }),
                embeddings: None,
            },
            MachineModels {
                answers: None,
                embeddings: Some(side(ModelUse::Cloud, None)),
            },
        ] {
            assert!(models.validate().is_err(), "{models:?}");
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn invalid_file_means_off_and_a_broken_project_file_keeps_off() {
        let home = tempfile::tempdir().expect("home");
        let repo = tempfile::tempdir().expect("repo");
        let previous = crate::state::rollup::set_test_config_home(Some(home.path().to_path_buf()));
        let layout = Layout::new(camino::Utf8Path::from_path(repo.path()).expect("utf8"));
        std::fs::write(
            home.path().join(MACHINE_FILE),
            "[answers]\nuse = \"local\"\n",
        )
        .expect("write machine file");
        let file = read_machine(&layout);
        assert!(file.problem.is_some());
        assert_eq!(file.models, MachineModels::all_off());

        for damaged in ["", "\n# nothing\n", "\0\0\0\0", "[answers]\n"] {
            std::fs::write(home.path().join(MACHINE_FILE), damaged).expect("damage");
            let file = read_machine(&layout);
            assert!(file.problem.is_some(), "{damaged:?}");
            assert_eq!(file.models, MachineModels::all_off(), "{damaged:?}");
        }

        std::fs::write(home.path().join(MACHINE_FILE), "[answers]\nuse = \"off\"\n")
            .expect("write machine file");
        layout.ensure_state_dir().expect("state dir");
        std::fs::write(layout.config_file(), "not = [ toml").expect("broken project");
        assert!(crate::config::load::load_config(&layout).is_err());
        assert_eq!(
            crate::local_model::egress::machine_answers(),
            Some(AnswersMode::Off)
        );
        crate::local_model::egress::clear_host_config_origins();
        crate::state::rollup::set_test_config_home(previous);
    }

    #[test]
    #[serial_test::serial(env)]
    fn a_broken_project_file_is_named_and_keeps_the_machine_address() {
        let home = tempfile::tempdir().expect("home");
        let repo = tempfile::tempdir().expect("repo");
        let previous = crate::state::rollup::set_test_config_home(Some(home.path().to_path_buf()));
        let layout = Layout::new(camino::Utf8Path::from_path(repo.path()).expect("utf8"));
        layout.ensure_state_dir().expect("state dir");
        std::fs::write(layout.config_file(), "not = [ toml").expect("broken project");
        let url = "http://192.0.2.7:9000";
        std::fs::write(
            home.path().join(MACHINE_FILE),
            format!("[answers]\nuse = \"local\"\nurl = \"{url}\"\n"),
        )
        .expect("write machine file");
        let error = crate::config::load::load_config(&layout).expect_err("broken");
        assert!(
            error.to_string().contains(layout.config_file().as_str()),
            "{error}"
        );
        let config = crate::config::load::config_of_machine_alone(&layout);
        assert_eq!(config.local_model.generation_url.as_deref(), Some(url));
        assert!(
            crate::local_model::egress::host_named_origins()
                .contains(&http_origin(url).expect("origin"))
        );
        crate::local_model::egress::clear_host_config_origins();
        crate::state::rollup::set_test_config_home(previous);
    }

    #[test]
    #[serial_test::serial(env)]
    fn a_refused_config_home_leaves_no_folder_behind() {
        let repo = tempfile::tempdir().expect("repo");
        let home = repo.path().join("made").join("home");
        let previous = crate::state::rollup::set_test_config_home(Some(home));
        let layout = Layout::new(camino::Utf8Path::from_path(repo.path()).expect("utf8"));
        let written = write_machine(&layout, &MachineModels::all_off());
        crate::state::rollup::set_test_config_home(previous);
        assert!(written.is_err(), "{written:?}");
        assert!(!repo.path().join("made").exists());
        assert!(repo.path().exists());
    }

    #[test]
    #[serial_test::serial(env)]
    fn reload_that_drops_an_origin_de_authorizes_it() {
        let home = tempfile::tempdir().expect("home");
        let repo = tempfile::tempdir().expect("repo");
        let previous = crate::state::rollup::set_test_config_home(Some(home.path().to_path_buf()));
        let layout = Layout::new(camino::Utf8Path::from_path(repo.path()).expect("utf8"));
        layout.ensure_state_dir().expect("state dir");
        std::fs::write(layout.config_file(), "").expect("project");
        let origin = http_origin("http://192.0.2.7:9000").expect("origin");
        std::fs::write(
            home.path().join(MACHINE_FILE),
            "[answers]\nuse = \"local\"\nurl = \"http://192.0.2.7:9000\"\n",
        )
        .expect("write machine file");
        crate::config::load::load_config(&layout).expect("load");
        assert!(crate::local_model::egress::host_named_origins().contains(&origin));
        std::fs::remove_file(home.path().join(MACHINE_FILE)).expect("remove");
        crate::config::load::load_config(&layout).expect("reload");
        assert!(!crate::local_model::egress::host_named_origins().contains(&origin));
        crate::local_model::egress::clear_host_config_origins();
        crate::state::rollup::set_test_config_home(previous);
    }

    #[test]
    #[serial_test::serial(env)]
    fn a_project_lan_url_is_not_host_named_by_a_machine_choice() {
        let home = tempfile::tempdir().expect("home");
        let repo = tempfile::tempdir().expect("repo");
        let previous = crate::state::rollup::set_test_config_home(Some(home.path().to_path_buf()));
        let layout = Layout::new(camino::Utf8Path::from_path(repo.path()).expect("utf8"));
        layout.ensure_state_dir().expect("state dir");
        std::fs::write(
            layout.config_file(),
            "[local_model]\nembedding_url = \"http://192.0.2.8:9000\"\n",
        )
        .expect("project");
        std::fs::write(
            home.path().join(MACHINE_FILE),
            format!("[answers]\nuse = \"local\"\nurl = \"{URL}\"\n"),
        )
        .expect("write machine file");
        crate::config::load::load_config(&layout).expect("load");
        let named = crate::local_model::egress::host_named_origins();
        assert!(named.contains(&http_origin(URL).expect("machine origin")));
        assert!(!named.contains(&http_origin("http://192.0.2.8:9000").expect("project origin")));
        crate::local_model::egress::clear_host_config_origins();
        crate::state::rollup::set_test_config_home(previous);
    }

    fn with_backup(default: ModelSide, backup: BackupSide) -> MachineModels {
        MachineModels {
            answers: Some(ModelSide {
                backup: Some(backup),
                ..default
            }),
            embeddings: None,
        }
    }

    fn cloud_side() -> ModelSide {
        ModelSide {
            provider: Some("openrouter".to_string()),
            ..ModelSide::new(ModelUse::Cloud)
        }
    }

    fn cloud_backup() -> BackupSide {
        BackupSide {
            provider: Some("openrouter".to_string()),
            ..BackupSide::new(ModelUse::Cloud)
        }
    }

    fn local_backup() -> BackupSide {
        BackupSide {
            url: Some(URL.to_string()),
            ..BackupSide::new(ModelUse::Local)
        }
    }

    #[test]
    fn a_backup_is_the_other_kind_and_keeps_its_rules() {
        let local = side(ModelUse::Local, Some(URL));
        assert!(
            with_backup(local.clone(), cloud_backup())
                .validate()
                .is_ok()
        );
        assert!(with_backup(cloud_side(), local_backup()).validate().is_ok());
        for models in [
            with_backup(local.clone(), local_backup()),
            with_backup(cloud_side(), cloud_backup()),
            with_backup(ModelSide::new(ModelUse::Off), cloud_backup()),
            with_backup(local.clone(), BackupSide::new(ModelUse::Cloud)),
            with_backup(local.clone(), BackupSide::new(ModelUse::Off)),
            with_backup(cloud_side(), BackupSide::new(ModelUse::Local)),
            MachineModels {
                answers: None,
                embeddings: Some(ModelSide {
                    backup: Some(cloud_backup()),
                    ..local.clone()
                }),
            },
        ] {
            assert!(models.validate().is_err(), "{models:?}");
        }
        let unknown = "[answers]\nuse = \"local\"\nurl = \"http://127.0.0.1:9000\"\n\
                       [answers.backup]\nuse = \"cloud\"\nkey = \"x\"\n";
        assert!(toml::from_str::<MachineModels>(unknown).is_err());
    }

    #[test]
    fn a_local_backup_is_configured_and_host_named() {
        let models = with_backup(cloud_side(), local_backup());
        assert_eq!(models.host_urls(), vec![URL.to_string()]);
        let mut config = project("");
        apply_machine(&mut config, &models, &|_| None);
        assert_eq!(config.local_model.generation_url.as_deref(), Some(URL));
        let mode = models.answers_mode().expect("mode");
        assert_eq!(mode.backup(), Some(AnswersMode::Local));
        assert!(matches!(mode.primary(), AnswersMode::Cloud { .. }));
    }

    #[test]
    fn explicit_cloud_replaces_the_machine_choice() {
        assert_eq!(
            AnswersMode::Off.with_explicit(Some(Provider::OpenRouter)),
            AnswersMode::Cloud {
                provider: Provider::OpenRouter,
                model: None
            }
        );
        assert_eq!(AnswersMode::Off.with_explicit(None), AnswersMode::Off);
    }
}
