use crate::config::model::Config;
use crate::impact::analysis::ImpactProvider;
use crate::impact::packet::{ImpactPacket, ReasonRole, RiskImpact, RiskReason};
use crate::impact::path_class::normalize_path;
use crate::index::test_mapping::is_test_path;
use crate::policy::protected_paths::ProtectedPathChecker;
use crate::policy::rules::Rules;
use miette::Result;

/// Provider that analyzes basic Git-level risk: path-based rules and change volume.
pub struct GitImpactProvider;

impl ImpactProvider for GitImpactProvider {
    fn name(&self) -> &'static str {
        "Git Impact Provider"
    }

    fn analyze(&self, packet: &ImpactPacket, rules: &Rules, config: &Config) -> Result<RiskImpact> {
        let mut reasons = Vec::new();

        // 1. Path-based risk (from rules.toml)
        let checker = ProtectedPathChecker::new(rules)?;
        for change in &packet.changes {
            let path_str = change.path.to_string_lossy();
            if checker.is_protected(&path_str) {
                let weight_mult = config.impact.get_path_weight(&change.path);
                let text = format!("Protected path hit: {} (weight: {})", path_str, weight_mult);
                let reason = if weight_mult >= 0.75 {
                    RiskReason::high(text)
                } else {
                    RiskReason::medium(text)
                };
                reasons.push(reason.with_plain(format!("protected path {path_str} changed")));
            }
        }

        // 2. Volume-based risk
        let mut weighted_file_count = 0.0;
        // Without tests, docs and lock files (0819).
        let mut production_file_count = 0.0;
        let mut production_files = 0usize;
        for change in &packet.changes {
            let weight = config.impact.get_path_weight(&change.path);
            weighted_file_count += weight;
            let path = normalize_path(&change.path.to_string_lossy());
            if weight >= 0.5
                && !is_test_path(&path)
                && !is_lock_file(&path)
                && !packet.production_unchanged(change)
            {
                production_file_count += weight;
                production_files += 1;
            }
        }
        if weighted_file_count >= 10.0 {
            let (role, plain) = if production_file_count >= 10.0 {
                (
                    ReasonRole::LargeChange,
                    format!("a large change, {production_files} files of code or settings"),
                )
            } else {
                (
                    ReasonRole::Other,
                    format!("{} files changed", packet.changes.len()),
                )
            };
            reasons.push(
                RiskReason::medium(format!(
                    "High volume: {:.2} weighted files changed",
                    weighted_file_count
                ))
                .with_role(role)
                .with_plain(plain),
            );
        } else if weighted_file_count >= 5.0 {
            reasons.push(RiskReason::low(format!(
                "Moderate volume: {:.2} weighted files changed",
                weighted_file_count
            )));
        }

        // 3. CI Self-Awareness Risk
        if config.coverage.ci_self_awareness.enabled {
            let ci_change = packet
                .ci_config_change
                .clone()
                .or_else(|| crate::index::ci_gates::is_ci_config_changed(&packet.changes));

            if let Some(ci_change) = ci_change {
                let mut ci_reasons: Vec<String> = Vec::new();
                for file in &ci_change.known_ci_files {
                    ci_reasons.push(format!("CI pipeline config change: {}", file));
                }
                for file in &ci_change.pre_commit_files {
                    ci_reasons.push(format!("Pre-commit hooks modified: {}", file));
                }
                for file in &ci_change.unknown_ci_files {
                    ci_reasons.push(format!("Unknown CI-like file changed: {}", file));
                }
                for file in &ci_change.generated_ci_files {
                    ci_reasons.push(format!("Generated CI file changed: {}", file));
                }
                ci_reasons.sort();

                reasons.extend(ci_reasons.into_iter().map(RiskReason::low));
            }
        }

        Ok(RiskImpact { reasons })
    }
}

fn is_lock_file(path: &str) -> bool {
    let path = path.replace('\\', "/");
    let name = path.rsplit('/').next().unwrap_or(&path);
    name.ends_with(".lock")
        || matches!(
            name,
            "package-lock.json"
                | "npm-shrinkwrap.json"
                | "pnpm-lock.yaml"
                | "go.sum"
                | "bun.lockb"
                | "packages.lock.json"
                | "gradle.lockfile"
        )
}
