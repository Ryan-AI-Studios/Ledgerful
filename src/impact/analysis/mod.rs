use crate::config::model::Config;
use crate::impact::packet::{ImpactPacket, RiskImpact, say_where};
use crate::policy::rules::Rules;
use miette::Result;

pub mod dead_code;
pub mod dependencies;
pub mod environment;
pub mod git;
pub mod gone_imports;
pub mod manifests;
pub mod semantic;
pub mod temporal;
pub mod unread;

/// Trait for modular impact analysis and risk scoring components.
pub trait ImpactProvider: Send + Sync {
    /// The unique name of this provider (for debugging and tracing).
    fn name(&self) -> &'static str;

    /// Analyzes the impact packet and returns the calculated risk impact.
    fn analyze(&self, packet: &ImpactPacket, rules: &Rules, config: &Config) -> Result<RiskImpact>;
}

/// Registry that orchestrates multiple impact analysis providers.
pub struct AnalysisRegistry {
    pub providers: Vec<Box<dyn ImpactProvider>>,
}

impl Default for AnalysisRegistry {
    fn default() -> Self {
        let mut registry = Self::new();
        registry.register(Box::new(git::GitImpactProvider));
        registry.register(Box::new(dependencies::DependencyImpactProvider));
        registry.register(Box::new(manifests::ManifestImpactProvider));
        registry.register(Box::new(semantic::SemanticImpactProvider));
        registry.register(Box::new(temporal::TemporalImpactProvider));
        registry.register(Box::new(environment::EnvironmentImpactProvider));
        registry.register(Box::new(dead_code::DeadCodeImpactProvider));
        registry.register(Box::new(unread::UnreadImpactProvider));
        registry.register(Box::new(gone_imports::GoneImportImpactProvider));
        registry
    }
}

impl AnalysisRegistry {
    pub fn new() -> Self {
        Self {
            providers: Vec::new(),
        }
    }

    pub fn register(&mut self, provider: Box<dyn ImpactProvider>) {
        self.providers.push(provider);
    }

    pub fn run(&self, packet: &mut ImpactPacket, rules: &Rules, config: &Config) -> Result<()> {
        let mut reasons = Vec::new();
        for provider in &self.providers {
            reasons.extend(provider.analyze(packet, rules, config)?.reasons);
        }
        // Before they are listed: the list takes equal texts for one reason.
        say_where(&mut reasons);
        packet.apply_risk_impact(RiskImpact { reasons });

        // Honesty: exclusions from the default list (0173 + 0502).
        // Provider weight still follows should_demote_pair on temporal_couplings.
        // pathMode=all counts tree-side audit pairs even though that helper returns false.
        packet.demoted_temporal_count =
            crate::impact::path_class::count_presented_temporal_exclusions(
                &packet.temporal_couplings,
                &packet.temporal_couplings_audit,
                &packet.discarded_tree_paths,
                &packet.path_mode,
                temporal::TEMPORAL_RISK_THRESHOLD,
            );

        packet.finalize_risk_level();

        Ok(())
    }
}

pub fn analyze_risk(packet: &mut ImpactPacket, rules: &Rules, config: &Config) -> Result<()> {
    let registry = AnalysisRegistry::default();
    registry.run(packet, rules, config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::impact::packet::{
        ChangedFile, FileAnalysisStatus, ReasonRole, RiskLevel, RiskReason,
    };
    use std::path::PathBuf;

    #[test]
    fn test_analyze_risk_low() {
        let mut packet = ImpactPacket::default();
        packet.changes.push(ChangedFile {
            path: PathBuf::from("README.md"),
            status: "Modified".to_string(),
            analysis_status: FileAnalysisStatus::default(),
            ..ChangedFile::default()
        });

        let rules = Rules::default();
        analyze_risk(&mut packet, &rules, &Config::default()).unwrap();

        assert_eq!(packet.risk_level, RiskLevel::Low);
    }

    #[test]
    fn test_analyze_risk_protected_path() {
        let mut packet = ImpactPacket::default();
        packet.changes.push(ChangedFile {
            path: PathBuf::from("Cargo.toml"),
            status: "Modified".to_string(),
            ..ChangedFile::default()
        });

        let rules = Rules {
            protected_paths: vec!["Cargo.toml".to_string()],
            ..Rules::default()
        };

        analyze_risk(&mut packet, &rules, &Config::default()).unwrap();

        assert_eq!(packet.risk_level, RiskLevel::High);
        assert!(
            packet
                .risk_reasons
                .iter()
                .any(|r| r.contains("Protected path hit"))
        );
    }

    #[test]
    fn reasons_about_one_name_in_two_files_say_the_file() {
        let load = crate::index::symbols::Symbol {
            name: "load".to_string(),
            kind: crate::index::symbols::SymbolKind::Function,
            is_public: true,
            cognitive_complexity: None,
            cyclomatic_complexity: None,
            line_start: None,
            line_end: None,
            qualified_name: None,
            byte_start: None,
            byte_end: None,
            entrypoint_kind: None,
            metadata: Default::default(),
        };
        let mut packet = files("src", 2);
        for change in &mut packet.changes {
            change.symbols = Some(vec![load.clone()]);
        }

        analyze_risk(&mut packet, &Rules::default(), &Config::default()).expect("risk");

        let expected = [
            "Public symbol in a changed file: load in src/file_0.rs",
            "Public symbol in a changed file: load in src/file_1.rs",
        ];
        assert_eq!(packet.risk_reasons, expected);
        // Each has its own level under its own text.
        for text in expected {
            assert_eq!(packet.reason_level(text), RiskLevel::Medium, "{text}");
        }
    }

    #[test]
    fn a_large_change_with_a_caller_outside_it_is_high() {
        let mut packet = ImpactPacket::default();
        // Ten production files: medium on their own.
        for i in 0..10 {
            packet.changes.push(ChangedFile {
                path: PathBuf::from(format!("src/file_{}.rs", i)),
                status: "Added".to_string(),
                ..ChangedFile::default()
            });
        }

        // A caller outside the change: a medium reason about code.
        packet
            .structural_couplings
            .push(crate::impact::packet::StructuralCoupling {
                caller_symbol_name: "A".to_string(),
                callee_symbol_name: "B".to_string(),
                caller_file_path: PathBuf::from("src/a.rs"),
                caller_is_test: false,
            });

        let rules = Rules::default();
        analyze_risk(&mut packet, &rules, &Config::default()).unwrap();

        assert_eq!(packet.risk_level, RiskLevel::High);
        assert!(packet.risk_reasons[0].starts_with("High volume"));
        assert!(
            packet
                .risk_reasons
                .iter()
                .any(|r| r.contains("High volume"))
        );
        assert!(
            packet
                .risk_reasons
                .iter()
                .any(|r| r.contains("Structurally coupled"))
        );
    }

    fn files(directory: &str, count: usize) -> ImpactPacket {
        ImpactPacket {
            changes: (0..count)
                .map(|i| ChangedFile {
                    path: PathBuf::from(format!("{directory}/file_{i}.rs")),
                    status: "Modified".to_string(),
                    ..ChangedFile::default()
                })
                .collect(),
            ..ImpactPacket::default()
        }
    }

    fn finalized(mut packet: ImpactPacket, reasons: Vec<RiskReason>) -> ImpactPacket {
        for reason in reasons {
            packet.add_risk_reason(reason);
        }
        packet.finalize_risk_level();
        packet
    }

    #[test]
    fn many_medium_reasons_stay_medium() {
        let reasons = (0..20)
            .map(|i| RiskReason::medium(format!("reason {i}")).with_role(ReasonRole::Code))
            .collect();
        let packet = finalized(files("src", 2), reasons);
        assert_eq!(packet.risk_level, RiskLevel::Medium);
    }

    #[test]
    fn the_strongest_reason_decides_and_comes_first() {
        let mut packet = finalized(
            files("src", 1),
            vec![
                RiskReason::low("a"),
                RiskReason::medium("c"),
                RiskReason::high("d"),
                RiskReason::medium("b"),
            ],
        );
        assert_eq!(packet.risk_level, RiskLevel::High);
        assert_eq!(packet.risk_reasons, ["d", "b", "c", "a"]);
        packet.finalize();
        assert_eq!(packet.risk_reasons, ["d", "b", "c", "a"]);

        // A report that was read back has no levels and keeps its order.
        let json = serde_json::to_string(&packet).expect("serialize");
        let mut loaded: ImpactPacket = serde_json::from_str(&json).expect("load");
        loaded.finalize();
        assert_eq!(loaded.risk_reasons, ["d", "b", "c", "a"]);
    }

    #[test]
    fn a_large_change_is_high_only_with_a_medium_reason_about_code() {
        let volume = || RiskReason::medium("volume").with_role(ReasonRole::LargeChange);
        let level = |other: Option<RiskReason>| {
            let mut reasons = vec![volume()];
            reasons.extend(other);
            finalized(files("src", 10), reasons).risk_level
        };
        assert_eq!(level(None), RiskLevel::Medium);
        assert_eq!(
            level(Some(RiskReason::medium("setting"))),
            RiskLevel::Medium
        );
        assert_eq!(
            level(Some(RiskReason::low("added").with_role(ReasonRole::Code))),
            RiskLevel::Medium
        );
        assert_eq!(
            level(Some(RiskReason::medium("edit").with_role(ReasonRole::Code))),
            RiskLevel::High
        );
    }

    #[test]
    fn tests_and_docs_make_no_large_change() {
        for directory in ["tests", "src"] {
            let mut packet = files(directory, 12);
            packet
                .structural_couplings
                .push(crate::impact::packet::StructuralCoupling {
                    caller_symbol_name: "a".to_string(),
                    callee_symbol_name: "b".to_string(),
                    caller_file_path: PathBuf::from("other/a.rs"),
                    caller_is_test: false,
                });
            analyze_risk(&mut packet, &Rules::default(), &Config::default()).expect("risk");
            let expected = if directory == "src" {
                RiskLevel::High
            } else {
                RiskLevel::Medium
            };
            assert_eq!(packet.risk_level, expected, "{directory}");
        }
    }

    #[test]
    fn lock_files_and_docs_are_no_code_of_a_large_change() {
        for (name, expected) in [
            ("a.rs", RiskLevel::High),
            ("go.sum", RiskLevel::Medium),
            ("a.md", RiskLevel::Medium),
        ] {
            // Enough of them, so that docs with their low weight reach the volume.
            let mut packet = files("src", 0);
            packet.changes = (0..120)
                .map(|i| ChangedFile {
                    path: PathBuf::from(format!("part{i}/{name}")),
                    status: "Modified".to_string(),
                    ..ChangedFile::default()
                })
                .collect();
            packet.add_risk_reason(RiskReason::medium("edit").with_role(ReasonRole::Code));
            analyze_risk(&mut packet, &Rules::default(), &Config::default()).expect("risk");
            assert_eq!(packet.risk_level, expected, "{name}");
        }
    }

    #[test]
    fn a_changed_signature_is_high_only_with_a_caller_that_was_left_alone() {
        for (caller_file, caller_is_test, expected) in [
            ("src/other.rs", false, RiskLevel::High),
            ("src/lib.rs", false, RiskLevel::Medium),
            ("src/other.rs", true, RiskLevel::Medium),
        ] {
            let mut packet = ImpactPacket::default();
            packet.changes.push(ChangedFile {
                path: PathBuf::from("src/lib.rs"),
                status: "Modified".to_string(),
                ..ChangedFile::default()
            });
            packet
                .signature_deltas
                .push(crate::impact::packet::SignatureDelta {
                    file_path: "src/lib.rs".to_string(),
                    symbol_name: "Function:parse_config".to_string(),
                    previous_signature: "fn parse_config()".to_string(),
                    current_signature: "fn parse_config(strict: bool)".to_string(),
                    change_class: "shape".to_string(),
                });
            packet
                .structural_couplings
                .push(crate::impact::packet::StructuralCoupling {
                    caller_symbol_name: "load_project".to_string(),
                    callee_symbol_name: "parse_config".to_string(),
                    caller_file_path: PathBuf::from(caller_file),
                    caller_is_test,
                });
            let mut cut = packet.clone();
            analyze_risk(&mut packet, &Rules::default(), &Config::default()).expect("risk");
            assert_eq!(
                packet.risk_level, expected,
                "{caller_file} {caller_is_test}: {:?}",
                packet.risk_reasons
            );
            // The list of calls was cut: nothing proves which function it means.
            cut.blast_radius = Some(crate::impact::packet::BlastRadius::default());
            analyze_risk(&mut cut, &Rules::default(), &Config::default()).expect("risk");
            assert_eq!(cut.risk_level, RiskLevel::Medium, "{caller_file}");
        }
    }
}
