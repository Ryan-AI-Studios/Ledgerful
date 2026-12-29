use crate::config::model::Config;
use crate::impact::analysis::ImpactProvider;
use crate::impact::packet::{ImpactPacket, RiskImpact, RiskReason, primary_changes};
use crate::impact::path_class::normalize_path;
use crate::index::test_mapping::is_test_path;
use crate::policy::rules::Rules;
use miette::Result;

/// Provider that analyzes environment-related risk: Infra, Env Vars, ADRs, and Advisories.
pub struct EnvironmentImpactProvider;

impl ImpactProvider for EnvironmentImpactProvider {
    fn name(&self) -> &'static str {
        "Environment Impact Provider"
    }

    fn analyze(
        &self,
        packet: &ImpactPacket,
        _rules: &Rules,
        config: &Config,
    ) -> Result<RiskImpact> {
        let mut reasons = Vec::new();

        // 1. Env Var Risk
        for dep in &packet.env_var_deps {
            if !dep.declared {
                // "New" only when the previous version proves it (0720). A
                // reference on lines left alone is not part of the change (0779).
                let label = if packet.analysis_mode == "prospective" {
                    "Undeclared environment variable"
                } else if packet.change_basis.new_env_vars.contains(dep) {
                    "New environment variable dependency"
                } else if packet.change_basis.kept_env_vars.contains(dep) {
                    continue;
                } else {
                    "Undeclared environment variable in a changed file"
                };
                // One that a production file reads too has its own entry there,
                // and the stronger reason of one text stands.
                let of_test = packet.change_basis.test_env_vars.contains(dep);
                reasons.push(
                    RiskReason::medium(format!("{label}: {}", dep.var_name)).for_test_code(of_test),
                );
            }
        }

        // 2. Runtime Usage Delta Risk
        for delta in &packet.runtime_usage_delta {
            let weight = config
                .impact
                .get_path_weight(std::path::Path::new(&delta.file_path));
            let of_test = is_test_path(&delta.file_path)
                || primary_changes(&packet.changes).into_iter().any(|change| {
                    normalize_path(&change.path.to_string_lossy())
                        == normalize_path(&delta.file_path)
                        && packet.is_test_code(change)
                });
            if delta.env_vars_current_count > delta.env_vars_previous_count {
                reasons.push(
                    RiskReason::medium(format!(
                        "New environment variable references in {} ({} -> {})",
                        delta.file_path,
                        delta.env_vars_previous_count,
                        delta.env_vars_current_count
                    ))
                    .for_test_code(of_test)
                    .for_path_weight(weight),
                );
            }
            if delta.env_vars_current_count == delta.env_vars_previous_count
                && delta.env_vars_current_count > 0
                && !delta.env_vars_previous.is_empty()
                && delta.env_vars_previous != delta.env_vars_current
            {
                let added: Vec<&str> = delta
                    .env_vars_current
                    .iter()
                    .filter(|v| !delta.env_vars_previous.contains(v))
                    .map(|s| s.as_str())
                    .collect();
                let removed: Vec<&str> = delta
                    .env_vars_previous
                    .iter()
                    .filter(|v| !delta.env_vars_current.contains(v))
                    .map(|s| s.as_str())
                    .collect();
                reasons.push(RiskReason::medium(format!(
                    "Environment variable identities changed in {} (added: {:?}, removed: {:?})",
                    delta.file_path, added, removed
                )).for_test_code(of_test).for_path_weight(weight));
            }
            if delta.config_keys_current_count > delta.config_keys_previous_count {
                reasons.push(
                    RiskReason::medium(format!(
                        "Configuration key references changed in {}",
                        delta.file_path
                    ))
                    .for_test_code(of_test)
                    .for_path_weight(weight),
                );
            }
        }

        // 3. Infrastructure Risk (Manifests)
        for manifest in &packet.deploy_manifest_changes {
            reasons.push(RiskReason::low(format!(
                "Deployment manifest change: {}",
                manifest.file.display()
            )));
        }

        // 4. Observability Risk
        for drift in &packet.trace_config_drift {
            reasons.push(RiskReason::low(format!(
                "Observability config drift: {}",
                drift.file.display()
            )));
        }

        // 5. ADR Staleness (Advisory)
        if config.coverage.adr_staleness.enabled {
            for decision in &packet.relevant_decisions {
                if let Some(days) = decision.staleness_days
                    && days > config.coverage.adr_staleness.threshold_days
                {
                    reasons.push(RiskReason::low(format!(
                        "Stale architectural context: {} ({} days old)",
                        decision.file_path.display(),
                        days
                    )));
                }
            }
        }

        Ok(RiskImpact { reasons })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::impact::packet::{RiskLevel, RuntimeUsageDelta};

    #[test]
    fn references_read_in_a_test_file_are_low() {
        for (path, expected) in [
            ("src/app.py", RiskLevel::Medium),
            ("src/tests.py", RiskLevel::Low),
            ("conftest.py", RiskLevel::Low),
            ("web/app.test.ts", RiskLevel::Low),
        ] {
            let packet = ImpactPacket {
                runtime_usage_delta: vec![RuntimeUsageDelta {
                    file_path: path.to_string(),
                    env_vars_current_count: 1,
                    env_vars_current: vec!["TOKEN".to_string()],
                    config_keys_current_count: 1,
                    ..RuntimeUsageDelta::default()
                }],
                ..ImpactPacket::default()
            };
            let impact = EnvironmentImpactProvider
                .analyze(&packet, &Rules::default(), &Config::default())
                .expect("analyze");
            let levels: Vec<_> = impact.reasons.iter().map(|reason| reason.level).collect();
            assert_eq!(levels, [expected, expected], "{path}");
        }
    }
}
