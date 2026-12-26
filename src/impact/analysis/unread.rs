//! A changed file that could not be read raises the risk: nothing else in the
//! report says that its symbols and imports are missing (0795).

use crate::config::model::Config;
use crate::impact::analysis::ImpactProvider;
use crate::impact::packet::{AnalysisStatus, ImpactPacket, RiskImpact};
use crate::policy::rules::Rules;
use miette::Result;

/// Enough for at least medium risk on its own. More files do not add to it.
const WEIGHT: u32 = 25;
const MAX_REASONS: usize = 10;
const PREFIX: &str = "Could not be read: ";
const MORE: &str = "more files that could not be read";

/// Whether `reason` was given by [`UnreadImpactProvider`].
pub(crate) fn is_unread_reason(reason: &str) -> bool {
    reason.starts_with(PREFIX) || (reason.starts_with(".. and ") && reason.ends_with(MORE))
}

pub struct UnreadImpactProvider;

impl ImpactProvider for UnreadImpactProvider {
    fn name(&self) -> &'static str {
        "Unread File Impact Provider"
    }

    fn analyze(
        &self,
        packet: &ImpactPacket,
        _rules: &Rules,
        _config: &Config,
    ) -> Result<RiskImpact> {
        let failed = |status: &AnalysisStatus| {
            matches!(
                status,
                AnalysisStatus::ExtractionFailed | AnalysisStatus::ReadFailed
            )
        };
        let mut paths: Vec<String> = packet
            .changes
            .iter()
            .filter(|change| {
                let status = &change.analysis_status;
                (failed(&status.symbols) || failed(&status.imports))
                    && !packet.change_basis.nothing_to_read.contains(&change.path)
            })
            .map(|change| change.path.to_string_lossy().replace('\\', "/"))
            .collect();
        paths.sort();
        paths.dedup();

        let weight = if paths.is_empty() { 0 } else { WEIGHT };
        let more = paths.len().saturating_sub(MAX_REASONS);
        let mut reasons: Vec<String> = paths
            .into_iter()
            .take(MAX_REASONS)
            .map(|path| format!("{PREFIX}{path}"))
            .collect();
        if more > 0 {
            reasons.push(format!(".. and {more} {MORE}"));
        }

        Ok(RiskImpact { weight, reasons })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{ChangeType, FileChange, RepoSnapshot};
    use crate::impact::analysis::analyze_risk;
    use crate::impact::orchestrator::map_snapshot_to_packet;
    use crate::impact::packet::RiskLevel;
    use std::path::PathBuf;

    #[test]
    fn a_file_that_could_not_be_read_raises_the_risk() {
        let repo = tempfile::tempdir().expect("repo");
        let deep = format!("function a() {{ return 1{}; }}\n", "+1".repeat(20_000));
        std::fs::write(repo.path().join("deep.ts"), deep).expect("deep");
        let change = |path: &str, change_type| FileChange {
            path: PathBuf::from(path),
            change_type,
            is_staged: false,
        };
        let snapshot = RepoSnapshot {
            head_hash: None,
            branch_name: None,
            is_clean: false,
            changes: vec![
                change("deep.ts", ChangeType::Modified),
                change("gone.ts", ChangeType::Deleted),
                // A planned path, as `--paths` gives it.
                change("planned.ts", ChangeType::Added),
                change("image.png", ChangeType::Added),
            ],
        };

        let mut packet = map_snapshot_to_packet(snapshot, repo.path()).expect("packet");
        analyze_risk(&mut packet, &Rules::default(), &Config::default()).expect("risk");

        let unread: Vec<&String> = packet
            .risk_reasons
            .iter()
            .filter(|reason| is_unread_reason(reason))
            .collect();
        assert_eq!(unread, ["Could not be read: deep.ts"]);
        assert!(packet.risk_level >= RiskLevel::Medium);
    }
}
