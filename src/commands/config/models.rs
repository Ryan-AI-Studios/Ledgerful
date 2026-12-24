//! `ledgerful config models`: show or write this machine's model choice.

use crate::commands::config_verify::{redact_url_query, strip_url_userinfo};
use crate::commands::helpers::get_layout_or_cwd_if_not_git;
use crate::config::machine::{
    MACHINE_FILE, MachineModels, ModelSide, ModelUse, machine_dir, read_machine, write_machine,
};
use crate::state::layout::Layout;
use miette::Result;
use serde::Serialize;

#[derive(Debug, Default)]
pub struct ModelsArgs {
    pub answers: Option<ModelUse>,
    pub embeddings: Option<ModelUse>,
    pub url: Option<String>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub dimensions: Option<usize>,
    pub json: bool,
}

pub fn execute_config_models(args: ModelsArgs) -> Result<()> {
    let layout = get_layout_or_cwd_if_not_git()?;
    let has_value = args.url.is_some() || args.model.is_some() || args.dimensions.is_some();
    if args.answers.is_none() && args.embeddings.is_none() {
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
        Some(problem) if current.refused || !both => {
            return Err(miette::miette!(
                "{problem}. Fix or delete it, or set --answers and --embeddings together."
            ));
        }
        Some(_) => MachineModels::default(),
        None => current.models,
    };

    if let Some(mode) = args.answers {
        let mut side = same_mode_or_new(models.answers.take(), mode);
        if args.provider.is_some() && args.provider != side.provider {
            side.provider = args.provider.clone();
            side.model = None;
        }
        if args.embeddings.is_none() {
            set_values(&mut side, &args);
        }
        models.answers = Some(side);
    }
    if let Some(mode) = args.embeddings {
        let mut side = same_mode_or_new(models.embeddings.take(), mode);
        if args.answers.is_none() {
            set_values(&mut side, &args);
        }
        models.embeddings = Some(side);
    }

    let path = write_machine(&layout, &models).map_err(|e| miette::miette!("{e}"))?;
    if args.json {
        for side in [&mut models.answers, &mut models.embeddings]
            .into_iter()
            .flatten()
        {
            side.url = side
                .url
                .take()
                .map(|url| redact_url_query(&strip_url_userinfo(&url)));
        }
        print_json(&models)?;
    } else {
        println!("Saved {}.", path.display());
        println!("`watch`, the daemon, MCP and the web server use it after a restart.");
    }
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
    let view = ModelsView {
        machine_file: machine_dir().map(|dir| dir.join(MACHINE_FILE).display().to_string()),
        problem: file.problem.clone(),
        answers: SideView {
            mode: answers.map(|side| side.mode),
            url: shown(local.generation_url.as_deref().unwrap_or(&local.base_url)),
            model: match cloud {
                Some(side) => side.model.clone(),
                None => named(&local.generation_model),
            },
            provider: cloud.and_then(|side| side.provider.clone()),
        },
        embeddings: SideView {
            mode: file.models.embeddings.as_ref().map(|side| side.mode),
            url: crate::embed::client::embedding_endpoint_url(local).and_then(shown),
            model: named(&local.embedding_model),
            provider: None,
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
    }
    Ok(())
}
