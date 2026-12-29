use crate::config::model::Config;
use crate::impact::analysis::ImpactProvider;
use crate::impact::packet::{
    ImpactPacket, RiskImpact, RiskReason, RuntimeUsageDelta, primary_changes,
};
use crate::impact::path_class::normalize_path;
use crate::index::test_mapping::is_test_path;
use crate::policy::rules::Rules;
use miette::Result;
use std::collections::BTreeSet;
use std::path::Path;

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
                // One that a production file reads too has its own entry there,
                // and each says its file (0827).
                let of_test = packet.change_basis.test_env_vars.contains(dep);
                let mut reason =
                    RiskReason::medium(format!("{label}: {}", dep.var_name)).for_test_code(of_test);
                if let Some(file) = packet.change_basis.env_dep_files.get(dep) {
                    let added = packet
                        .runtime_usage_delta
                        .iter()
                        .find(|delta| adds(delta, file, &dep.var_name));
                    // The line of a swap names it, with the name it replaces.
                    if !prospective && added.is_some_and(is_swap) {
                        continue;
                    }
                    // It stands for a part of the count line and weighs the same.
                    // A file with fewer names than before had no such line.
                    if !prospective
                        && added.is_some_and(|delta| {
                            delta.env_vars_current_count >= delta.env_vars_previous_count
                        })
                    {
                        reason = reason.for_path_weight(config.impact.get_path_weight(file));
                    }
                    if !prospective {
                        named.insert((file.as_path(), dep.var_name.as_str()));
                    }
                    let path = normalize_path(&file.to_string_lossy());
                    reason = reason.about(&path, &dep.var_name, None);
                }
                reasons.push(reason);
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
            let of_test = is_test_path(&delta.file_path)
                || primary_changes(&packet.changes).into_iter().any(|change| {
                    normalize_path(&change.path.to_string_lossy())
                        == normalize_path(&delta.file_path)
                        && packet.is_test_code(change)
                });
            let grew = delta.env_vars_current_count > delta.env_vars_previous_count;
            // A new name can also come while others go.
            if !is_swap(delta)
                && (grew || !prospective)
                && (!left.is_empty() || (grew && added.is_empty()))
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
                reasons.push(
                    RiskReason::medium(text)
                        .for_test_code(of_test)
                        .for_path_weight(weight),
                );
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
                reasons.push(
                    RiskReason::medium(text)
                        .for_test_code(of_test)
                        .for_path_weight(weight),
                );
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

/// As many names as before, but not the same ones.
fn is_swap(delta: &RuntimeUsageDelta) -> bool {
    delta.env_vars_current_count == delta.env_vars_previous_count
        && !delta.env_vars_previous.is_empty()
        && delta.env_vars_previous != delta.env_vars_current
}

/// Whether `file` has `name` now and did not have it before.
fn adds(delta: &RuntimeUsageDelta, file: &Path, name: &str) -> bool {
    Path::new(&delta.file_path) == file
        && delta.env_vars_current.iter().any(|v| v == name)
        && !delta.env_vars_previous.iter().any(|v| v == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::impact::packet::RiskLevel;
    use crate::index::env_schema::EnvVarDep;

    /// `src/a.ts` and `src/b.ts` read `NAME`, which is not declared.
    fn two_readers(mode: &str) -> ImpactPacket {
        let mut packet = ImpactPacket {
            analysis_mode: mode.to_string(),
            ..ImpactPacket::default()
        };
        for path in ["src/a.ts", "src/b.ts"] {
            let dep = EnvVarDep {
                var_name: "NAME".to_string(),
                declared: false,
                evidence: format!("Referenced in {path}"),
            };
            packet
                .change_basis
                .env_dep_files
                .insert(dep.clone(), path.into());
            packet.env_var_deps.push(dep);
        }
        packet
    }

    #[test]
    fn a_name_that_two_files_read_says_the_file() {
        for (mode, label) in [
            ("prospective", "Undeclared environment variable"),
            ("", "Undeclared environment variable in a changed file"),
        ] {
            let mut packet = two_readers(mode);
            crate::impact::analysis::analyze_risk(
                &mut packet,
                &Rules::default(),
                &Config::default(),
            )
            .expect("risk");
            assert_eq!(
                packet.risk_reasons,
                [
                    format!("{label}: NAME in src/a.ts"),
                    format!("{label}: NAME in src/b.ts"),
                ]
            );
        }
    }

    #[test]
    fn a_new_name_weighs_like_the_count_line_it_stands_for() {
        let mut config = Config::default();
        config.impact.risk_weights.insert("ts".to_string(), 0.1);
        for (previous, expected) in [
            (vec![], RiskLevel::Low),
            (
                vec!["OLD".to_string(), "TWO".to_string()],
                RiskLevel::Medium,
            ),
        ] {
            let mut packet = two_readers("");
            packet.env_var_deps.truncate(1);
            packet.runtime_usage_delta = vec![RuntimeUsageDelta {
                file_path: "src/a.ts".to_string(),
                env_vars_previous_count: previous.len(),
                env_vars_previous: previous,
                env_vars_current_count: 1,
                env_vars_current: vec!["NAME".to_string()],
                ..RuntimeUsageDelta::default()
            }];
            let impact = EnvironmentImpactProvider
                .analyze(&packet, &Rules::default(), &config)
                .expect("analyze");
            let levels: Vec<_> = impact.reasons.iter().map(|reason| reason.level).collect();
            assert_eq!(levels, [expected]);
        }
    }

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
