use crate::config::model::Config;
use crate::impact::analysis::ImpactProvider;
use crate::impact::packet::{ImpactPacket, RiskImpact, RiskReason};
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
                reasons.push(RiskReason::medium(format!("{label}: {}", dep.var_name)));
            }
        }

        // 2. Runtime Usage Delta Risk
        for delta in &packet.runtime_usage_delta {
            let weight = config
                .impact
                .get_path_weight(std::path::Path::new(&delta.file_path));
            if delta.env_vars_current_count > delta.env_vars_previous_count {
                reasons.push(
                    RiskReason::medium(format!(
                        "New environment variable references in {} ({} -> {})",
                        delta.file_path,
                        delta.env_vars_previous_count,
                        delta.env_vars_current_count
                    ))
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
                )).for_path_weight(weight));
            }
            if delta.config_keys_current_count > delta.config_keys_previous_count {
                reasons.push(
                    RiskReason::medium(format!(
                        "Configuration key references changed in {}",
                        delta.file_path
                    ))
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
