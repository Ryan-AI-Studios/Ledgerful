use crate::config::model::Config;
use crate::impact::analysis::ImpactProvider;
use crate::impact::enrichment::removed_callers::REMOVED_EVIDENCE;
use crate::impact::packet::{BlastRadius, ImpactPacket, RiskImpact, StructuralCoupling};
use crate::impact::temporal::TouchedPaths;
use crate::index::call_graph::VALUE_EVIDENCE;
use crate::policy::rules::Rules;
use miette::Result;
use std::collections::BTreeSet;
use std::path::Path;

/// Whether every edge behind the coupling is a function handed over by name,
/// so the caller does not call it there (0797).
fn only_by_name(blast: &BlastRadius, coupling: &StructuralCoupling) -> bool {
    let mut edges = blast
        .edges
        .iter()
        .filter(|e| {
            e.hop == 1
                && e.from_symbol == coupling.caller_symbol_name
                && e.to_symbol == coupling.callee_symbol_name
                && Path::new(&e.from_file) == coupling.caller_file_path
        })
        .peekable();
    edges.peek().is_some()
        && edges.all(|e| {
            e.evidence
                .trim_start_matches(REMOVED_EVIDENCE)
                .starts_with(VALUE_EVIDENCE)
        })
}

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
        // The callers a reader has to look at first: outside the change, then
        // inside, then tests. The order is kept otherwise.
        let touched = TouchedPaths::of(&packet.changes);
        let mut callers: Vec<_> = packet.structural_couplings.iter().collect();
        callers.sort_by_key(|c| (c.caller_is_test, touched.contains(&c.caller_file_path)));
        // The reason tells names only: one that reads like an earlier one, for a
        // caller of the same name in another file, goes behind all others.
        let mut told = BTreeSet::new();
        let (first, repeated): (Vec<_>, Vec<_>) = callers
            .into_iter()
            .partition(|c| told.insert((&c.caller_symbol_name, &c.callee_symbol_name)));
        // Cap at 2 to avoid weight explosion
        for coupling in first.into_iter().chain(repeated).take(2) {
            structural_weight += weight_per_caller;
            let (caller, callee) = (&coupling.caller_symbol_name, &coupling.callee_symbol_name);
            // Two functions of one name would read as one that calls itself (0788).
            let place = if caller == callee {
                let path = coupling.caller_file_path.to_string_lossy();
                format!(" ({})", path.replace('\\', "/"))
            } else {
                String::new()
            };
            let blast = packet.blast_radius.as_ref();
            // A file calls or names it; "uses" is right for both.
            let verb = if coupling.is_file_use()
                || blast.is_some_and(|blast| only_by_name(blast, coupling))
            {
                "uses"
            } else {
                "calls"
            };
            reasons.push(format!(
                "Structurally coupled: {caller}{place} {verb} {callee}"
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

    #[test]
    fn callers_outside_the_change_are_named_first_and_tests_last() {
        use crate::impact::packet::{ChangedFile, StructuralCoupling};
        let caller = |name: &str| StructuralCoupling {
            caller_symbol_name: name.to_string(),
            callee_symbol_name: "f".to_string(),
            caller_file_path: PathBuf::from(if name.contains("in") {
                "src/in.rs"
            } else {
                "src/out.rs"
            }),
            caller_is_test: name.contains("test"),
        };
        let cases: [(&[&str], &[&str]); 11] = [
            (&[], &[]),
            (&["a_test_in"], &["a_test_in"]),
            (&["a_test_in", "b_test_out"], &["b_test_out", "a_test_in"]),
            (&["a_test_in", "b_in"], &["b_in", "a_test_in"]),
            (
                &["a_test_out", "b_test_in", "c_in", "d_out"],
                &["d_out", "c_in"],
            ),
            (&["a_in", "b_in", "c_out"], &["c_out", "a_in"]),
            (&["a_out", "b_out", "c_out"], &["a_out", "b_out"]),
            (
                &["a_test_out", "b_test_out", "c_in"],
                &["c_in", "a_test_out"],
            ),
            // Callers of one name.
            (&["a_out", "a_out", "b_out"], &["a_out", "b_out"]),
            (&["a_out", "a_out", "b_test_in"], &["a_out", "b_test_in"]),
            (&["a_out", "a_out"], &["a_out", "a_out"]),
        ];
        for (callers, told) in cases {
            let packet = ImpactPacket {
                changes: vec![ChangedFile {
                    path: PathBuf::from("src/in.rs"),
                    ..ChangedFile::default()
                }],
                structural_couplings: callers.iter().map(|name| caller(name)).collect(),
                ..ImpactPacket::default()
            };
            let impact = DependencyImpactProvider
                .analyze(&packet, &Rules::default(), &Config::default())
                .expect("analyze");
            let expected: Vec<String> = told
                .iter()
                .map(|name| format!("Structurally coupled: {name} calls f"))
                .collect();
            assert_eq!(impact.reasons, expected, "{callers:?}");
            assert_eq!(impact.weight, 15 * told.len() as u32);
        }
    }

    #[test]
    fn a_caller_with_the_name_of_what_it_calls_is_told_with_its_file() {
        use crate::impact::packet::StructuralCoupling;
        let packet = ImpactPacket {
            structural_couplings: vec![StructuralCoupling {
                caller_symbol_name: "load".to_string(),
                callee_symbol_name: "load".to_string(),
                caller_file_path: PathBuf::from("src").join("data.ts"),
                caller_is_test: false,
            }],
            ..ImpactPacket::default()
        };
        let impact = DependencyImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .expect("analyze");
        assert_eq!(
            impact.reasons,
            ["Structurally coupled: load (src/data.ts) calls load"]
        );
    }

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
