//! Per-ecosystem selector for the fast-scope plan (0691, folding in 0690).
//!
//! `classify_fast_plan_prefix` asks `FastEcosystem::for_mapped_source` which
//! planner owns a packet that survived the SharedInfra, embedded-lookup,
//! NonCodeCheap and EmptyChanges stages. `None` means no planner exists and
//! the caller refuses (the 0687 refusal).

use super::embedded::RustCrates;
use crate::platform::repository::{DetectionEvidence, DetectionWarning, RepositoryProfile};

/// Trigger text for "no fast planner for this repository" (the 0687 refusal).
/// Byte-identical to the literal that `scoped.rs` carried before this track.
pub(super) const NO_PLANNER_TRIGGER: &str = "no Rust project at the repository root, so fast scope has no Cargo plan; run `ledgerful verify --scope full` or set [[verify.steps]] in config";

/// Which ecosystem plans a fast run on the mapped-source path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FastEcosystem {
    Cargo,
    Deno,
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
}
