//! Reasons and weight for what changed in package manifests (0769).

use crate::config::model::Config;
use crate::impact::analysis::ImpactProvider;
use crate::impact::packet::{
    DependencyChange, DependencyEdit, DependencyKind, ImpactPacket, ManifestDifference, RiskImpact,
    RiskReason,
};
use crate::policy::rules::Rules;
use crate::util::text::truncate_chars;
use miette::Result;
use std::path::Path;

/// Of dependencies, and as many of new or deleted manifests.
const MAX_REASONS: usize = 10;
/// The longest part of a name that a reason shows.
const MAX_NAME: usize = 200;

pub struct ManifestImpactProvider;

impl ImpactProvider for ManifestImpactProvider {
    fn name(&self) -> &'static str {
        "Manifest Impact Provider"
    }

    fn analyze(
        &self,
        packet: &ImpactPacket,
        _rules: &Rules,
        config: &Config,
    ) -> Result<RiskImpact> {
        let manifests = packet.change_basis.manifests.as_deref().unwrap_or_default();
        let several = manifests.len() > 1;
        let mut reasons = Vec::new();
        let mut dependencies = Vec::new();

        for manifest in manifests {
            let path = shown(&manifest.path);
            match &manifest.difference {
                ManifestDifference::Added => {
                    reasons.push(RiskReason::low(format!("New package manifest: {path}")));
                }
                ManifestDifference::Deleted => {
                    reasons.push(RiskReason::low(format!("Package manifest deleted: {path}")));
                }
                ManifestDifference::Dependencies(changes) => {
                    let path_weight = config.impact.get_path_weight(&manifest.path);
                    for change in changes {
                        let rank = strongest(change);
                        let mut text = reason(change);
                        if several {
                            text = format!("{text} ({path})");
                        }
                        // A change of what ships is medium (0819).
                        let reason = if rank != DependencyKind::Development
                            && change.edit != DependencyEdit::Settings
                        {
                            RiskReason::medium(text)
                        } else {
                            RiskReason::low(text)
                        };
                        dependencies.push((rank, reason.for_path_weight(path_weight)));
                    }
                }
            }
        }

        if reasons.len() > MAX_REASONS {
            let more = reasons.len() - MAX_REASONS;
            reasons.truncate(MAX_REASONS);
            reasons.push(RiskReason::low(format!(
                ".. and {more} more new or deleted package manifests"
            )));
        }

        // Stable: within one kind the order of the files and names stays.
        dependencies.sort_by_key(|(rank, _)| *rank);
        let more = dependencies.len().saturating_sub(MAX_REASONS);
        // The line that only counts keeps the level of what it leaves out.
        let omitted_level = dependencies
            .iter()
            .skip(MAX_REASONS)
            .map(|(_, reason)| reason.level)
            .max();
        reasons.extend(
            dependencies
                .into_iter()
                .take(MAX_REASONS)
                .map(|(_, reason)| reason),
        );
        if let Some(level) = omitted_level {
            reasons.push(RiskReason::new(
                level,
                format!(".. and {more} more dependency changes"),
            ));
        }

        Ok(RiskImpact { reasons })
    }
}

/// A move counts as the stronger of its two sections.
fn strongest(change: &DependencyChange) -> DependencyKind {
    match change.edit {
        DependencyEdit::Moved { from } => change.kind.min(from),
        _ => change.kind,
    }
}

fn reason(change: &DependencyChange) -> String {
    let label = match change.kind {
        DependencyKind::Normal => "Dependency",
        DependencyKind::Build => "Build dependency",
        DependencyKind::Development => "Development dependency",
    };
    let name = truncate_chars(&change.name, MAX_NAME);
    match &change.edit {
        DependencyEdit::Added { requirement } => format!("{label} added: {name} {requirement}"),
        DependencyEdit::Changed { old, new } => format!("{label} changed: {name} {old} → {new}"),
        DependencyEdit::Removed => format!("{label} removed: {name}"),
        DependencyEdit::Settings => format!("{label} settings changed: {name}"),
        DependencyEdit::Moved { from } => format!(
            "Dependency changed: {name}: {} → {}",
            section(*from),
            section(change.kind)
        ),
    }
}

fn section(kind: DependencyKind) -> &'static str {
    match kind {
        DependencyKind::Normal => "normal",
        DependencyKind::Build => "build",
        DependencyKind::Development => "development",
    }
}

fn shown(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}
