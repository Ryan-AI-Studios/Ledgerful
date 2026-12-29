use crate::config::model::Config;
use crate::impact::analysis::ImpactProvider;
use crate::impact::packet::{ImpactPacket, RiskImpact, RiskReason, RuntimeUsageDelta};
use crate::policy::rules::Rules;
use miette::Result;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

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
        let prospective = packet.analysis_mode == "prospective";
        // The file and name of each line that names one variable.
        let mut named: BTreeSet<(&Path, &str)> = BTreeSet::new();
        for dep in &packet.env_var_deps {
            if !dep.declared {
                // "New" only when the previous version proves it (0720). A
                // reference on lines left alone is not part of the change (0779).
                let label = if prospective {
                    "Undeclared environment variable"
                } else if packet.change_basis.new_env_vars.contains(dep) {
                    "New environment variable dependency"
                } else if packet.change_basis.kept_env_vars.contains(dep) {
                    continue;
                } else {
                    "Undeclared environment variable in a changed file"
                };
                let mut reason = RiskReason::medium(format!("{label}: {}", dep.var_name));
                let file = packet.change_basis.env_dep_files.get(dep);
                if let Some(file) = file.map(PathBuf::as_path)
                    && !prospective
                {
                    // The line of the swap names it, with the name it replaces.
                    if swapped_in(packet, file, &dep.var_name) {
                        continue;
                    }
                    named.insert((file, dep.var_name.as_str()));
                    // A line that stands for a part of a count line weighs
                    // what that line weighs.
                    if adds_to_a_line(packet, file, &dep.var_name) {
                        reason = reason.for_path_weight(config.impact.get_path_weight(file));
                    }
                }
                push_once(&mut reasons, reason);
            }
        }

        // 2. Runtime Usage Delta Risk
        for delta in &packet.runtime_usage_delta {
            let file = Path::new(&delta.file_path);
            let weight = config.impact.get_path_weight(file);
            let added: Vec<&str> = delta
                .env_vars_current
                .iter()
                .filter(|v| !delta.env_vars_previous.contains(v))
                .map(|s| s.as_str())
                .collect();
            // What no other line says about this file.
            let left: Vec<&str> = added
                .iter()
                .copied()
                .filter(|name| !named.contains(&(file, *name)))
                .collect();
            let (declared, undeclared): (Vec<&str>, Vec<&str>) = left
                .iter()
                .copied()
                .partition(|name| packet.change_basis.declared_env_vars.contains(*name));
            if delta.env_vars_current_count > delta.env_vars_previous_count
                && (added.is_empty() || !left.is_empty())
            {
                let mut text = format!(
                    "New environment variable references in {} ({} -> {})",
                    delta.file_path, delta.env_vars_previous_count, delta.env_vars_current_count
                );
                if !prospective {
                    if !declared.is_empty() {
                        text.push_str(&format!(", declared: {}", declared.join(", ")));
                    }
                    if !undeclared.is_empty() {
                        text.push_str(&format!(", not declared: {}", undeclared.join(", ")));
                    }
                }
                reasons.push(RiskReason::medium(text).for_path_weight(weight));
            }
            if is_swap(delta) {
                let removed: Vec<&str> = delta
                    .env_vars_previous
                    .iter()
                    .filter(|v| !delta.env_vars_current.contains(v))
                    .map(|s| s.as_str())
                    .collect();
                let mut text = format!(
                    "Environment variable identities changed in {} (added: {:?}, removed: {:?})",
                    delta.file_path, added, removed
                );
                if !prospective && !declared.is_empty() {
                    text.push_str(&format!(", declared: {}", declared.join(", ")));
                }
                reasons.push(RiskReason::medium(text).for_path_weight(weight));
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

/// As many names as before, but not the same ones.
fn is_swap(delta: &RuntimeUsageDelta) -> bool {
    delta.env_vars_current_count == delta.env_vars_previous_count
        && !delta.env_vars_previous.is_empty()
        && delta.env_vars_previous != delta.env_vars_current
}

/// Whether `file` has as many names as before and `name` is one of the new ones.
fn swapped_in(packet: &ImpactPacket, file: &Path, name: &str) -> bool {
    adds_to_a_line(packet, file, name)
        && packet
            .runtime_usage_delta
            .iter()
            .any(|delta| Path::new(&delta.file_path) == file && is_swap(delta))
}

/// Whether a count or identities line of `file` would name `name` as added.
fn adds_to_a_line(packet: &ImpactPacket, file: &Path, name: &str) -> bool {
    packet.runtime_usage_delta.iter().any(|delta| {
        Path::new(&delta.file_path) == file
            && delta.env_vars_current_count >= delta.env_vars_previous_count
            && delta.env_vars_current.iter().any(|v| v == name)
            && !delta.env_vars_previous.iter().any(|v| v == name)
    })
}

/// Two files can give the same text: it is said once, at the stronger level.
fn push_once(reasons: &mut Vec<RiskReason>, reason: RiskReason) {
    match reasons.iter_mut().find(|known| known.text == reason.text) {
        Some(known) => known.level = known.level.max(reason.level),
        None => reasons.push(reason),
    }
}
