use crate::config::model::Config;
use crate::impact::analysis::ImpactProvider;
use crate::impact::packet::{ImpactPacket, RiskImpact};
use crate::policy::rules::Rules;
use miette::Result;
use std::collections::BTreeSet;

fn model_weight(kind: &str, weight_mult: f64) -> u32 {
    let weight = if kind == "GENERATED" { 20 } else { 35 };
    (weight as f64 * weight_mult) as u32
}

/// Provider that analyzes dependency-related risk: coupling, data contracts, and APIs.
pub struct DependencyImpactProvider;

impl ImpactProvider for DependencyImpactProvider {
    fn name(&self) -> &'static str {
        "Dependency Impact Provider"
    }

    fn analyze(
        &self,
        packet: &ImpactPacket,
        _rules: &Rules,
        config: &Config,
    ) -> Result<RiskImpact> {
        let mut total_weight = 0;
        let mut reasons = Vec::new();

        // 1. Structural Coupling Risk
        let weight_per_caller = 15;
        let mut structural_weight = 0;
        for (i, coupling) in packet.structural_couplings.iter().enumerate() {
            if i >= 2 {
                break;
            } // Cap at 2 to avoid weight explosion
            structural_weight += weight_per_caller;
            reasons.push(format!(
                "Structurally coupled: {} calls {}",
                coupling.caller_symbol_name, coupling.callee_symbol_name
            ));
        }
        total_weight += structural_weight;

        // Routes and models of a compared file are reasons only when they
        // changed (0732). A path can be listed twice; it is compared once.
        let compared = packet.change_basis.surfaces.as_ref();

        // 2. Data Contract Risk
        let mut counted = BTreeSet::new();
        for change in &packet.changes {
            let weight_mult = config.impact.get_path_weight(&change.path);
            match compared.and_then(|files| files.get(&change.path)?.models.as_ref()) {
                Some(models) => {
                    if counted.insert(&change.path) {
                        for model in models {
                            total_weight += model_weight(&model.kind, weight_mult);
                            let what = if model.removed { "removed" } else { "changed" };
                            reasons.push(format!(
                                "Data model {what}: {} ({})",
                                model.name, model.kind
                            ));
                        }
                    }
                }
                None => {
                    for model in &change.data_models {
                        total_weight += model_weight(&model.model_kind, weight_mult);
                        reasons.push(format!(
                            "Data model changed: {} ({})",
                            model.model_name, model.model_kind
                        ));
                    }
                }
            }
        }

        // 3. API Surface Risk
        let mut counted = BTreeSet::new();
        for change in &packet.changes {
            let weight_mult = config.impact.get_path_weight(&change.path);
            let route_weight = (30.0 * weight_mult) as u32;
            match compared.and_then(|files| files.get(&change.path)?.routes.as_ref()) {
                Some(routes) => {
                    if counted.insert(&change.path) {
                        for route in routes {
                            let what = if route.removed {
                                "removal"
                            } else {
                                "route change"
                            };
                            reasons.push(format!(
                                "Public API {what}: {} {}",
                                route.method, route.path_pattern
                            ));
                            total_weight += route_weight;
                        }
                    }
                }
                None => {
                    for route in &change.api_routes {
                        reasons.push(format!(
                            "Public API route change: {} {}",
                            route.method, route.path_pattern
                        ));
                        total_weight += route_weight;
                    }
                }
            }
        }

        // 4. SDK Dependencies
        if let Some(ref delta) = packet.sdk_dependencies_delta {
            for sdk in &delta.added {
                reasons.push(format!("New SDK dependency: {}", sdk.sdk_name));
                total_weight += 5;
            }
            for sdk in &delta.modified {
                reasons.push(format!("Modified SDK dependency: {}", sdk.sdk_name));
                total_weight += 3;
            }
        }

        // 5. Cross-Service Impact
        if let Some(ref delta) = packet.service_map_delta {
            let count = delta.affected_services.len();
            if count >= config.coverage.services.cross_service_elevation_threshold as usize {
                reasons.push(format!("Cross-service change affecting {} services", count));
                total_weight += 10;
            }
        }

        Ok(RiskImpact {
            weight: total_weight,
            reasons,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::DependencyImpactProvider;
    use crate::config::model::Config;
    use crate::impact::analysis::ImpactProvider;
    use crate::impact::packet::{ImpactPacket, Service, ServiceMapDelta};
    use crate::policy::rules::Rules;
    use std::path::PathBuf;

    fn named(name: &str) -> Service {
        Service {
            name: name.to_string(),
            directory: PathBuf::from(name),
            routes: Vec::new(),
            data_models: Vec::new(),
            owners: Vec::new(),
            runtime_name: None,
            queues: Vec::new(),
            topics: Vec::new(),
            rpc_endpoints: Vec::new(),
        }
    }

    fn packet_with(affected: &[&str], extra_services: &[&str]) -> ImpactPacket {
        let mut names: Vec<&str> = affected.to_vec();
        names.extend(extra_services.iter().copied());
        names.sort_unstable();
        names.dedup();
        ImpactPacket {
            service_map_delta: Some(ServiceMapDelta {
                services: names.iter().copied().map(named).collect(),
                affected_services: affected.iter().map(|name| (*name).to_string()).collect(),
                cross_service_edges: Vec::new(),
                total_services: names.len(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn cross_service_elevation_counts_filtered_affected_services() {
        let config = Config::default();
        assert_eq!(
            config.coverage.services.cross_service_elevation_threshold,
            2
        );
        let rules = Rules::default();
        let provider = DependencyImpactProvider;

        // "src" is the directory label and "billing" is a neighbor. Neither is affected.
        let one = packet_with(&["web"], &["src", "billing"]);
        let one_impact = provider.analyze(&one, &rules, &config).unwrap();
        assert!(
            one_impact
                .reasons
                .iter()
                .all(|reason| !reason.contains("Cross-service change affecting")),
            "{:?}",
            one_impact.reasons
        );
        assert_eq!(one_impact.weight, 0);

        let two = packet_with(&["billing", "web"], &["notify"]);
        let two_impact = provider.analyze(&two, &rules, &config).unwrap();
        assert_eq!(
            two_impact.reasons,
            vec!["Cross-service change affecting 2 services".to_string()]
        );
        assert_eq!(two_impact.weight, 10);
    }
}
