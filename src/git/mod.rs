pub mod blob;
pub mod classify;
pub mod commit;
pub mod diff;
pub mod ignore;
pub mod local_read;
pub mod metadata;
pub mod numstat;
pub mod repo;
pub mod status;

pub use blob::read_head_blob;
pub use commit::{git_command, git_command_with_policy};

use crate::platform::process_policy::ProcessPolicyError;
use miette::Diagnostic;
use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error, Diagnostic)]
pub enum GitError {
    #[error("Failed to read .gitignore at {path}")]
    ReadIgnoreFailed {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("Failed to write .gitignore at {path}")]
    WriteIgnoreFailed {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("Failed to discover git repository at {path}")]
    #[diagnostic(help("Ensure the directory is within a git repository."))]
    RepoDiscoveryFailed {
        path: String,
        #[source]
        source: Box<gix::Error>,
    },

    #[error("Failed to open git repository at {path}")]
    RepoOpenFailed {
        path: String,
        #[source]
        source: Box<gix::Error>,
    },

    #[error("Process policy denied git command")]
    ProcessPolicy {
        #[source]
        source: ProcessPolicyError,
    },

    #[error("Failed to run git show --numstat")]
    NumstatSpawn {
        #[source]
        source: std::io::Error,
    },

    #[error("git show --numstat failed: {stderr}")]
    NumstatFailed { stderr: String },

    #[error("Failed to parse numstat record: invalid or missing {field} field")]
    NumstatParse { field: &'static str },

    #[error("Failed to read git HEAD")]
    HeadFailed {
        #[source]
        source: Box<gix::Error>,
    },

    #[error("Failed to start git status")]
    StatusPlatform {
        #[source]
        source: Box<gix::Error>,
    },

    #[error("Failed to iterate git status")]
    StatusIter {
        #[source]
        source: Box<gix::Error>,
    },

    #[error("Failed to read git status item")]
    StatusItem {
        #[source]
        source: Box<gix::Error>,
    },

    #[error("Failed to read HEAD commit")]
    HeadCommitFailed {
        #[source]
        source: Box<gix::Error>,
    },

    #[error("Failed to walk git history")]
    HistoryWalkFailed {
        #[source]
        source: Box<gix::Error>,
    },

    #[error("Failed to read commit time")]
    CommitTimeFailed {
        #[source]
        source: Box<gix::Error>,
    },

    #[error("Shallow clone detected")]
    #[diagnostic(help(
        "Temporal analysis requires full history. Run `git fetch --unshallow` to fix."
    ))]
    ShallowClone,

    #[error("Failed to determine whether the repository is shallow")]
    ShallowCheckFailed {
        #[source]
        source: Box<gix::Error>,
    },

    #[error("Failed to convert a Git path to a platform path")]
    PathConversionFailed {
        #[source]
        source: Box<gix::Error>,
    },

    #[error(
        "Insufficient history for temporal analysis (found {found} commits, need at least {required})"
    )]
    InsufficientHistory { found: usize, required: usize },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeType {
    Added,
    Modified,
    Deleted,
    Renamed { old_path: PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FileChange {
    pub path: PathBuf,
    pub change_type: ChangeType,
    pub is_staged: bool,
}

#[derive(Debug, Clone)]
pub struct RepoSnapshot {
    pub head_hash: Option<String>,
    pub branch_name: Option<String>,
    pub is_clean: bool,
    pub changes: Vec<FileChange>,
}
