//! `ledgerful config models`: show or write this machine's model choice.

use crate::commands::config_verify::{redact_url_query, strip_url_userinfo};
use crate::commands::helpers::get_layout_or_cwd_if_not_git;
use crate::config::machine::{
    BackupSide, MACHINE_FILE, MachineModels, ModelSide, ModelUse, machine_dir, read_machine,
    write_machine,
};
use crate::state::layout::Layout;
use miette::Result;
use serde::Serialize;

/// The values of `--backup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum BackupUse {
    Local,
    Cloud,
    None,
}

#[derive(Debug, Default)]
pub struct ModelsArgs {
    pub answers: Option<ModelUse>,
    pub embeddings: Option<ModelUse>,
    pub url: Option<String>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub dimensions: Option<usize>,
    pub backup: Option<BackupUse>,
    pub backup_url: Option<String>,
    pub backup_model: Option<String>,
    pub backup_provider: Option<String>,
    pub json: bool,
}

impl ModelsArgs {
    fn has_backup_value(&self) -> bool {
        self.backup_url.is_some() || self.backup_model.is_some() || self.backup_provider.is_some()
    }
}

pub fn execute_config_models(args: ModelsArgs) -> Result<()> {
    let layout = get_layout_or_cwd_if_not_git()?;
    let has_value = args.url.is_some() || args.model.is_some() || args.dimensions.is_some();
    let names_backup = args.backup.is_some() || args.has_backup_value();
    if args.backup == Some(BackupUse::None) && args.has_backup_value() {
        return Err(miette::miette!(
            "--backup none removes the backup and takes no other --backup option."
        ));
    }
    if args.answers.is_none() && args.embeddings.is_none() && !names_backup {
        if has_value || args.provider.is_some() {
            return Err(miette::miette!(
                "Name the side with --answers or --embeddings."
            ));
        }
        return show(&layout, args.json);
    }
    if has_value && args.answers.is_some() == args.embeddings.is_some() {
        return Err(miette::miette!(
            "--url, --model and --dimensions apply to one side: give --answers or --embeddings, not both."
        ));
    }
    if args.provider.is_some() && args.answers.is_none() {
        return Err(miette::miette!("--provider belongs to --answers cloud."));
    }

    let current = read_machine(&layout);
    let both = args.answers.is_some() && args.embeddings.is_some();
    let mut models = match current.problem {
        // A broken file may be replaced whole, never half.
        Some(problem) if current.refused => return Err(miette::miette!("{problem}.")),
        Some(problem) if !both => {
            return Err(miette::miette!(
                "{problem}. Fix or delete it, or set --answers and --embeddings together."
            ));
        }
        Some(_) => MachineModels::default(),
        None => current.models,
    };
    if names_backup && args.answers.is_none() && models.answers.is_none() {
        return Err(miette::miette!(
            "A backup needs a default on this machine: add --answers local --url <address>, or --answers cloud --provider <name>."
        ));
    }
    let mut dropped_backup = false;

    if let Some(mode) = args.answers {
        let previous = models.answers.take();
        // The backup is the other kind, so it never fits another mode.
        dropped_backup = args.backup.is_none()
            && previous
                .as_ref()
                .is_some_and(|side| side.mode != mode && side.backup.is_some());
        let mut side = same_mode_or_new(previous, mode);
        if args.provider.is_some() && args.provider != side.provider {
            side.provider = args.provider.clone();
            side.model = None;
        }
        if args.embeddings.is_none() {
            set_values(&mut side, &args);
        }
        models.answers = Some(side);
    }
    if names_backup && let Some(side) = &mut models.answers {
        set_backup(side, &args)?;
    }
    if let Some(mode) = args.embeddings {
        let mut side = same_mode_or_new(models.embeddings.take(), mode);
        if args.answers.is_none() {
            set_values(&mut side, &args);
        }
        models.embeddings = Some(side);
    }

    let path = write_machine(&layout, &models).map_err(|e| miette::miette!("{e}"))?;
    if dropped_backup {
        eprintln!("Removed the backup: it does not fit the new answers choice.");
    }
    if args.json {
        for side in [&mut models.answers, &mut models.embeddings]
            .into_iter()
            .flatten()
        {
            redact(&mut side.url);
            if let Some(backup) = &mut side.backup {
                redact(&mut backup.url);
            }
        }
        print_json(&models)?;
    } else {
        println!("Saved {}.", path.display());
        println!("`watch`, the daemon, MCP and the web server use it after a restart.");
    }
    Ok(())
}

fn redact(url: &mut Option<String>) {
    *url = url
        .take()
        .map(|url| redact_url_query(&strip_url_userinfo(&url)));
}

fn set_backup(side: &mut ModelSide, args: &ModelsArgs) -> Result<()> {
    let mode = match args.backup {
        Some(BackupUse::None) => {
            side.backup = None;
            return Ok(());
        }
        Some(BackupUse::Local) => Some(ModelUse::Local),
        Some(BackupUse::Cloud) => Some(ModelUse::Cloud),
        None => None,
    };
    let previous = side.backup.take();
    let mut backup = match mode {
        Some(mode) => previous
            .filter(|backup| backup.mode == mode)
            .unwrap_or_else(|| BackupSide::new(mode)),
        None => previous.ok_or_else(|| {
            miette::miette!("There is no backup yet: add --backup local or --backup cloud.")
        })?,
    };
    if args.backup_provider.is_some() && args.backup_provider != backup.provider {
        backup.provider = args.backup_provider.clone();
        backup.model = None;
    }
    if let Some(url) = &args.backup_url {
        backup.url = Some(url.trim().to_string());
    }
    if let Some(model) = &args.backup_model {
        backup.model = Some(model.trim().to_string());
    }
    side.backup = Some(backup);
    Ok(())
}

/// Keep what was set for a side that stays in its mode.
fn same_mode_or_new(previous: Option<ModelSide>, mode: ModelUse) -> ModelSide {
    previous
        .filter(|side| side.mode == mode)
        .unwrap_or_else(|| ModelSide::new(mode))
}

fn set_values(side: &mut ModelSide, args: &ModelsArgs) {
    if let Some(url) = &args.url {
        side.url = Some(url.trim().to_string());
    }
    if let Some(model) = &args.model {
        side.model = Some(model.trim().to_string());
    }
    if let Some(dimensions) = args.dimensions {
        side.dimensions = Some(dimensions);
    }
}

fn print_json<T: Serialize>(value: &T) -> Result<()> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| miette::miette!("Failed to serialize the model choice: {e}"))?;
    println!("{text}");
    Ok(())
}

/// One side as it is in effect for this project.
#[derive(Serialize)]
struct SideView {
    /// `None`: not chosen on this machine; project and environment decide.
    #[serde(rename = "use")]
    mode: Option<ModelUse>,
    url: Option<String>,
    model: Option<String>,
    provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    backup: Option<BackupView>,
}

#[derive(Serialize)]
struct BackupView {
    #[serde(rename = "use")]
    mode: ModelUse,
    url: Option<String>,
    model: Option<String>,
    provider: Option<String>,
}

#[derive(Serialize)]
struct ModelsView {
    machine_file: Option<String>,
    problem: Option<String>,
    answers: SideView,
    embeddings: SideView,
}

fn show(layout: &Layout, json: bool) -> Result<()> {
    let file = read_machine(layout);
    let config = crate::config::load_config(layout)?;
    let local = &config.local_model;
    let shown = |url: &str| {
        Some(url.trim())
            .filter(|url| !url.is_empty())
            .map(|url| redact_url_query(&strip_url_userinfo(url)))
    };
    let named = |name: &str| Some(name.to_string()).filter(|n| !n.is_empty());
    let answers = file.models.answers.as_ref();
    let cloud = answers.filter(|side| side.mode == ModelUse::Cloud);
    let local_url = shown(local.generation_url.as_deref().unwrap_or(&local.base_url));
    let backup = answers.and_then(|side| side.backup.as_ref()).map(|backup| {
        // A local backup is shown as it is in effect, like a local default.
        let is_local = backup.mode == ModelUse::Local;
        BackupView {
            mode: backup.mode,
            url: local_url.clone().filter(|_| is_local),
            model: if is_local {
                named(&local.generation_model)
            } else {
                backup.model.clone()
            },
            provider: backup.provider.clone(),
        }
    });
    let view = ModelsView {
        machine_file: machine_dir().map(|dir| dir.join(MACHINE_FILE).display().to_string()),
        problem: file.problem.clone(),
        answers: SideView {
            mode: answers.map(|side| side.mode),
            // Under a cloud default, a local address belongs to the backup.
            url: local_url.filter(|_| cloud.is_none()),
            model: match cloud {
                Some(side) => side.model.clone(),
                None => named(&local.generation_model),
            },
            provider: cloud.and_then(|side| side.provider.clone()),
            backup,
        },
        embeddings: SideView {
            mode: file.models.embeddings.as_ref().map(|side| side.mode),
            url: crate::embed::client::embedding_endpoint_url(local).and_then(shown),
            model: named(&local.embedding_model),
            provider: None,
            backup: None,
        },
    };
    if json {
        return print_json(&view);
    }
    if let Some(path) = &view.machine_file {
        println!("Machine file: {path}");
    }
    if let Some(problem) = &view.problem {
        println!("Problem: {problem}");
    }
    for (name, side) in [("answers", &view.answers), ("embeddings", &view.embeddings)] {
        match side.mode {
            Some(mode) => println!("{name}: {} (this machine)", mode.as_str()),
            None => println!("{name}: not chosen on this machine (project and environment decide)"),
        }
        for (key, value) in [
            ("provider", &side.provider),
            ("url", &side.url),
            ("model", &side.model),
        ] {
            if let Some(value) = value {
                println!("  {key}: {value}");
            }
        }
        if let Some(backup) = &side.backup {
            println!("  backup: {}", backup.mode.as_str());
            for (key, value) in [
                ("provider", &backup.provider),
                ("url", &backup.url),
                ("model", &backup.model),
            ] {
                if let Some(value) = value {
                    println!("    {key}: {value}");
                }
            }
        }
    }
    Ok(())
}
