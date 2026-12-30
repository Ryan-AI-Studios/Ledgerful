use crate::config::load::load_config;
use crate::config::model::Config;
use crate::state::layout::Layout;
use miette::Result;

pub use crate::state::layout::{
    LEDGERFUL_STATE_DIR_ENV, get_layout, get_layout_or_cwd_if_not_git, get_repo_root,
    resolve_state_dir, resolve_state_dir_override,
};

/// Put `context` before an error and keep its help, which is lost when the
/// error is only formatted into a new message.
pub(crate) fn with_context_and_help(context: &str, error: &miette::Report) -> miette::Report {
    match error.help() {
        Some(help) => miette::miette!(help = help.to_string(), "{context}: {error}"),
        None => miette::miette!("{context}: {error}"),
    }
}

pub fn load_ledger_config(layout: &Layout) -> Result<Config> {
    load_config(layout)
}
