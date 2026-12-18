//! Per-ecosystem selector for the fast-scope plan (0691, folding in 0690).
//!
//! `classify_fast_plan_prefix` asks `FastEcosystem::for_repository` which
//! planner owns a packet that survived the SharedInfra, embedded-lookup,
//! NonCodeCheap and EmptyChanges stages. `None` means no planner exists and
//! the caller refuses (the 0687 refusal).

use super::embedded::RustCrates;
use crate::platform::repository::{DetectionEvidence, DetectionWarning, RepositoryProfile};
use std::path::Path;

/// Trigger text for "no fast planner for this repository" (the 0687 refusal).
/// Byte-identical to the literal that `scoped.rs` carried before this track.
pub(super) const NO_PLANNER_TRIGGER: &str = "no Rust project at the repository root, so fast scope has no Cargo plan; run `ledgerful verify --scope full` or set [[verify.steps]] in config";

/// Which ecosystem plans a fast run on the mapped-source path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FastEcosystem {
    Cargo,
    Deno,
    /// Python project: a root Python marker with no Rust, Node, Deno or foreign marker.
    Python,
    /// Go project: a root `go.mod` with no Rust, Node or Deno manifest, no Python
    /// marker and no other foreign marker.
    Go,
    /// Node project: a root `package.json`, parsed or not, with no Rust, Deno,
    /// Python, Go or other foreign root marker.
    Node,
}

impl FastEcosystem {
    /// `None` = no planner (the 0687 refusal).
    ///
    /// `Cargo` is the exact negation of the 0687 guard. `Deno` needs a parsed
    /// Deno config and no Node signal at all (not even a `package.json` that
    /// failed to parse, which leaves `profile.node` empty but keeps the
    /// `FoundPackageJson` evidence), and no ambiguity about which Deno config
    /// file Deno reads. Rust wins every tie.
    pub(super) fn for_mapped_source(
        profile: &RepositoryProfile,
        detected: RustCrates,
    ) -> Option<Self> {
        if profile.rust.is_some() || detected != RustCrates::Absent {
            Some(Self::Cargo)
        } else if profile.deno.is_some()
            && profile.node.is_none()
            && !profile
                .evidence
                .contains(&DetectionEvidence::FoundPackageJson)
            && !profile
                .warnings
                .contains(&DetectionWarning::AmbiguousDenoConfig)
        {
            Some(Self::Deno)
        } else {
            None
        }
    }

    /// Cargo, then Deno (`for_mapped_source`), then Python, then Go, then Node,
    /// then none.
    pub(super) fn for_repository(
        profile: &RepositoryProfile,
        detected: RustCrates,
        repo_root: &Path,
    ) -> Option<Self> {
        Self::for_mapped_source(profile, detected)
            .or_else(|| {
                super::python::is_python_only_project(profile, repo_root).then_some(Self::Python)
            })
            .or_else(|| super::go::is_go_only_project(profile, repo_root).then_some(Self::Go))
            .or_else(|| super::node::is_node_only_project(profile, repo_root).then_some(Self::Node))
    }
}

/// 0697, 0705: true when `--scope fast` has a Deno, Python, Go or Node planner for this
/// repository, judged with `RustCrates::Absent`: a root Rust project (`profile.rust`)
/// already selects Cargo, and the caller returns early when nested crates were
/// found. The four variants are matched explicitly,
/// so an ecosystem added later does not inherit the widening of the dirty gate.
pub(crate) fn fast_planner_owns_repository(profile: &RepositoryProfile, repo_root: &Path) -> bool {
    matches!(
        FastEcosystem::for_repository(profile, RustCrates::Absent, repo_root),
        Some(FastEcosystem::Deno | FastEcosystem::Python | FastEcosystem::Go | FastEcosystem::Node)
    )
}
