use crate::config::model::Config;
use crate::impact::analysis::ImpactProvider;
use crate::impact::packet::{ImpactPacket, RiskImpact, SymbolChange, primary_changes, symbol_id};
use crate::index::signature::SignatureChangeClass;
use crate::policy::rules::Rules;
use miette::Result;
use std::collections::BTreeSet;

/// Provider that analyzes semantic risk: centrality and reachability.
pub struct SemanticImpactProvider;

impl ImpactProvider for SemanticImpactProvider {
    fn name(&self) -> &'static str {
        "Semantic Impact Provider"
    }

    fn analyze(
        &self,
        packet: &ImpactPacket,
        _rules: &Rules,
        _config: &Config,
    ) -> Result<RiskImpact> {
        let mut total_weight = 0;
        let mut reasons = Vec::new();

        // 1. Centrality Risk
        for risk in &packet.centrality_risks {
            if risk.entrypoints_reachable >= 5 {
                reasons.push(format!(
                    "High centrality: changed symbol '{}' can reach {} entry points",
                    risk.symbol_name, risk.entrypoints_reachable
                ));
                total_weight += 15;
            }
        }

        // 2. Entrypoint and Public Symbol Changes
        for change in primary_changes(&packet.changes) {
            let reasons_before = reasons.len();
            let weight_mult = _config.impact.get_path_weight(&change.path);
            let comparison = packet.symbol_comparison(change);
            let mut first_internal = true;
            // Nothing outside the tests of the file was edited.
            if packet.production_unchanged(change) {
                continue;
            }

            // Symbols that the previous version had and this one lacks.
            if let Some(comparison) = comparison {
                let suffix = if comparison.removal_proven {
                    "removed"
                } else {
                    "in a changed file"
                };
                for sym in &comparison.missing {
                    if sym.is_public {
                        let (class, weight) = symbol_class(sym.is_exported(), &mut first_internal);
                        reasons.push(format!("{class} symbol {suffix}: {}", sym.name));
                        total_weight += (weight * weight_mult) as u32;
                    }
                    if let Some(ref kind) = sym.entrypoint_kind {
                        if kind == "ENTRYPOINT" {
                            reasons.push(format!("Entry point {suffix}: {}", sym.name));
                            total_weight += (20.0 * weight_mult) as u32;
                        } else if kind == "HANDLER" {
                            reasons.push(format!("Handler {suffix}: {}", sym.name));
                            total_weight += (15.0 * weight_mult) as u32;
                        }
                    }
                }
            }

            if let Some(ref symbols) = change.symbols {
                // Prospective --paths (0284): presence is not "modified".
                // File-level continue skips the whole per-symbol loop
                // (`is_public` and sibling `entrypoint_kind`).
                if packet.analysis_mode == "prospective" {
                    let exported = symbols.iter().filter(|s| s.is_exported()).count();
                    // Without an exported one, every `is_public` one is internal.
                    let (class, kind, n) = if exported > 0 {
                        ("Public", "public", exported)
                    } else {
                        let internal = symbols.iter().filter(|s| s.is_public).count();
                        ("Internal", "internal", internal)
                    };
                    if n > 0 {
                        let path = crate::impact::path_class::normalize_path(
                            &change.path.to_string_lossy(),
                        );
                        reasons.push(format!(
                            "{class} API present (prospective): {path} ({n} {kind} symbol(s))"
                        ));
                    }
                    continue;
                }
                for sym in symbols {
                    let state = packet.symbol_change(change, sym);
                    // Not edited: no claim and no weight (0720).
                    if state == Some(SymbolChange::Unchanged) {
                        continue;
                    }
                    // Access before counts too: losing it breaks callers.
                    let id = symbol_id(sym);
                    let public =
                        sym.is_exported() || comparison.is_some_and(|c| c.narrowed.contains(&id));
                    let internal = sym.is_public
                        || comparison.is_some_and(|c| c.narrowed_internal.contains(&id));
                    if public || internal {
                        let (class, weight) = symbol_class(public, &mut first_internal);
                        let verb = match (change.status.as_str(), state) {
                            ("Added", _) | (_, Some(SymbolChange::Added)) => Some("added"),
                            ("Deleted", _) => Some("deleted"),
                            (_, Some(_)) => Some("modified"),
                            (_, None) => None,
                        };
                        reasons.push(match verb {
                            Some(verb) => format!("{class} symbol {verb}: {}", sym.name),
                            None => format!("{class} symbol in a changed file: {}", sym.name),
                        });
                        total_weight += (weight * weight_mult) as u32;
                    }
                    if let Some(ref kind) = sym.entrypoint_kind {
                        let known = state.is_some() || change.status == "Deleted";
                        let suffix = if known {
                            "changed"
                        } else {
                            "in a changed file"
                        };
                        if kind == "ENTRYPOINT" {
                            reasons.push(format!("Entry point {suffix}: {}", sym.name));
                            total_weight += (20.0 * weight_mult) as u32;
                        } else if kind == "HANDLER" {
                            reasons.push(format!("Handler {suffix}: {}", sym.name));
                            total_weight += (15.0 * weight_mult) as u32;
                        }
                    }
                }
            }

            // What no symbol reason covers still has to show (0720).
            if let Some(comparison) = comparison {
                // A new file is already named by its symbols, if it has any.
                let unnamed = reasons.len() == reasons_before;
                let path =
                    crate::impact::path_class::normalize_path(&change.path.to_string_lossy());
                // Without public symbols a private edit never counted; keep it so.
                let has_public = change.symbols.iter().flatten().any(|s| s.is_public)
                    || comparison.missing.iter().any(|s| s.is_public);
                let label = if comparison.outside_changed
                    && (unnamed || change.status != "Added")
                    && (has_public || !crate::index::test_mapping::is_test_path(&path))
                {
                    Some("Code outside known symbols changed")
                } else if comparison.private_changed && unnamed && has_public {
                    Some("Private code changed")
                } else {
                    None
                };
                if let Some(label) = label {
                    reasons.push(format!("{label}: {path}"));
                    total_weight += (30.0 * weight_mult) as u32;
                }
            }
        }

        // 3. Function signature shape changes (0088) — beside Public symbol modified,
        // not replacing it. Shape only; cosmetic/unknown are not scored.
        // Floor claim: name the symbol and show old → new. Never claim completeness.
        let only_tests: BTreeSet<_> = primary_changes(&packet.changes)
            .into_iter()
            .filter(|change| packet.production_unchanged(change))
            .map(|change| change.path.to_string_lossy())
            .collect();
        for delta in &packet.signature_deltas {
            if delta.change_class != SignatureChangeClass::Shape.as_str()
                || only_tests.contains(delta.file_path.as_str())
            {
                continue;
            }
            reasons.push(format!(
                "Signature changed: {}: {} → {}",
                delta.symbol_name, delta.previous_signature, delta.current_signature
            ));
            total_weight += 30;
        }

        Ok(RiskImpact {
            weight: total_weight,
            reasons,
        })
    }
}

/// The word of a symbol reason and its weight before the path multiplier. The
/// first internal one of a file weighs as much as `Private code changed`, so
/// that an internal edit never ranks below a private one.
fn symbol_class(public: bool, first_internal: &mut bool) -> (&'static str, f64) {
    if public {
        ("Public", 30.0)
    } else if std::mem::take(first_internal) {
        ("Internal", 30.0)
    } else {
        ("Internal", 15.0)
    }
}

#[cfg(test)]
mod public_symbol_verb_tests {
    use super::*;
    use crate::impact::packet::{CentralityRisk, ChangedFile};
    use crate::index::symbols::{Symbol, SymbolKind};
    use std::path::PathBuf;

    fn public_sym(name: &str) -> Symbol {
        Symbol {
            name: name.to_string(),
            kind: SymbolKind::Function,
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
        }
    }

    fn private_sym(name: &str) -> Symbol {
        let mut s = public_sym(name);
        s.is_public = false;
        s
    }

    fn internal_sym(name: &str) -> Symbol {
        let mut s = public_sym(name);
        s.metadata.insert(
            crate::index::symbols::META_NARROWED_VISIBILITY.to_string(),
            "true".to_string(),
        );
        s
    }

    #[test]
    fn internal_symbols_weigh_less_after_the_first_of_each_file() {
        let mut packet = ImpactPacket::default();
        packet.changes.push(file_with_symbols(
            "src/lib.rs",
            "Added",
            vec![internal_sym("inner"), internal_sym("other")],
        ));
        packet.changes.push(file_with_symbols(
            "src/next.rs",
            "Added",
            vec![internal_sym("far")],
        ));
        let impact = SemanticImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .unwrap();
        assert_eq!(
            impact.reasons,
            [
                "Internal symbol added: inner",
                "Internal symbol added: other",
                "Internal symbol added: far",
            ]
        );
        assert_eq!(impact.weight, 30 + 15 + 30);
    }

    #[test]
    fn prospective_presence_counts_exported_symbols_first() {
        let mut packet = prospective_packet();
        packet.changes.push(file_with_symbols(
            "src/a.rs",
            "Modified",
            vec![public_sym("a"), internal_sym("b")],
        ));
        packet.changes.push(file_with_symbols(
            "src/b.rs",
            "Modified",
            vec![internal_sym("c"), internal_sym("d"), private_sym("e")],
        ));
        let impact = SemanticImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .unwrap();
        assert_eq!(
            impact.reasons,
            [
                "Public API present (prospective): src/a.rs (1 public symbol(s))",
                "Internal API present (prospective): src/b.rs (2 internal symbol(s))",
            ]
        );
        assert_eq!(impact.weight, 0);
    }

    fn prospective_packet() -> ImpactPacket {
        ImpactPacket {
            analysis_mode: "prospective".to_string(),
            ..ImpactPacket::default()
        }
    }

    fn file_with_symbols(path: &str, status: &str, symbols: Vec<Symbol>) -> ChangedFile {
        ChangedFile {
            path: PathBuf::from(path),
            status: status.to_string(),
            old_path: None,
            is_staged: false,
            symbols: Some(symbols),
            imports: None,
            runtime_usage: None,
            analysis_status: Default::default(),
            analysis_warnings: Vec::new(),
            api_routes: Vec::new(),
            data_models: Vec::new(),
            ci_gates: Vec::new(),
        }
    }

    fn packet_with_status(status: &str, sym_name: &str) -> ImpactPacket {
        let mut packet = ImpactPacket::default();
        packet.changes.push(ChangedFile {
            path: PathBuf::from("src/lib.rs"),
            status: status.to_string(),
            old_path: None,
            is_staged: false,
            symbols: Some(vec![public_sym(sym_name)]),
            imports: None,
            runtime_usage: None,
            analysis_status: Default::default(),
            analysis_warnings: Vec::new(),
            api_routes: Vec::new(),
            data_models: Vec::new(),
            ci_gates: Vec::new(),
        });
        packet
    }

    #[test]
    fn added_status_uses_public_symbol_added_verb() {
        let packet = packet_with_status("Added", "brand_new");
        let impact = SemanticImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .unwrap();
        assert!(
            impact
                .reasons
                .iter()
                .any(|r| r == "Public symbol added: brand_new"),
            "expected Public symbol added, got {:?}",
            impact.reasons
        );
        assert!(
            impact
                .reasons
                .iter()
                .all(|r| !r.starts_with("Public symbol modified:")),
            "Added must not say modified: {:?}",
            impact.reasons
        );
        assert!(impact.weight >= 30);
    }

    #[test]
    fn modified_status_without_previous_version_claims_no_change() {
        let packet = packet_with_status("Modified", "existing");
        let impact = SemanticImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .unwrap();
        assert!(
            impact
                .reasons
                .iter()
                .any(|r| r == "Public symbol in a changed file: existing"),
            "expected the in-a-changed-file wording, got {:?}",
            impact.reasons
        );
        assert!(impact.weight >= 30);
    }

    #[test]
    fn deleted_and_renamed_status_wording() {
        for (status, prefix) in [
            ("Deleted", "Public symbol deleted:"),
            ("Renamed", "Public symbol in a changed file:"),
        ] {
            let packet = packet_with_status(status, "sym");
            let impact = SemanticImpactProvider
                .analyze(&packet, &Rules::default(), &Config::default())
                .unwrap();
            assert!(
                impact.reasons.iter().any(|r| r.starts_with(prefix)),
                "status {status}: expected prefix {prefix}, got {:?}",
                impact.reasons
            );
            assert!(impact.weight >= 30);
        }
    }

    #[test]
    fn prospective_two_public_symbols_presence_weight_zero() {
        let mut packet = prospective_packet();
        packet.changes.push(file_with_symbols(
            "src/lib.rs",
            "Modified",
            vec![public_sym("a"), public_sym("b")],
        ));
        let impact = SemanticImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .unwrap();
        assert_eq!(
            impact.reasons,
            vec!["Public API present (prospective): src/lib.rs (2 public symbol(s))".to_string()]
        );
        assert!(
            impact
                .reasons
                .iter()
                .all(|r| !r.starts_with("Public symbol modified:")),
            "prospective must not say modified: {:?}",
            impact.reasons
        );
        assert_eq!(impact.weight, 0);
    }

    #[test]
    fn prospective_entrypoint_kind_does_not_emit_changed() {
        let mut packet = prospective_packet();
        let mut ep = public_sym("main_entry");
        ep.entrypoint_kind = Some("ENTRYPOINT".to_string());
        packet
            .changes
            .push(file_with_symbols("src/main.rs", "Modified", vec![ep]));
        let impact = SemanticImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .unwrap();
        assert!(
            impact
                .reasons
                .iter()
                .all(|r| !r.starts_with("Entry point changed:")),
            "prospective must not say Entry point changed: {:?}",
            impact.reasons
        );
        assert_eq!(impact.weight, 0);
        assert!(
            impact
                .reasons
                .iter()
                .any(|r| r == "Public API present (prospective): src/main.rs (1 public symbol(s))")
        );
    }

    #[test]
    fn prospective_zero_public_symbols_no_presence_reason() {
        let mut packet = prospective_packet();
        packet.changes.push(file_with_symbols(
            "src/internal.rs",
            "Modified",
            vec![private_sym("hidden")],
        ));
        let impact = SemanticImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .unwrap();
        assert!(
            impact
                .reasons
                .iter()
                .all(|r| !r.starts_with("Public API present (prospective):")),
            "no public symbols: {:?}",
            impact.reasons
        );
        assert_eq!(impact.weight, 0);
    }

    #[test]
    fn prospective_backslash_path_normalized_in_presence() {
        let mut packet = prospective_packet();
        packet.changes.push(file_with_symbols(
            r"src\foo.rs",
            "Modified",
            vec![public_sym("x")],
        ));
        let impact = SemanticImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .unwrap();
        assert!(
            impact
                .reasons
                .iter()
                .any(|r| r == "Public API present (prospective): src/foo.rs (1 public symbol(s))"),
            "expected / path, got {:?}",
            impact.reasons
        );
        assert!(
            impact.reasons.iter().all(|r| !r.contains(r"src\foo.rs")),
            "must not emit backslash path: {:?}",
            impact.reasons
        );
    }

    #[test]
    fn prospective_multi_file_presence_set() {
        let mut packet = prospective_packet();
        packet.changes.push(file_with_symbols(
            "src/a.rs",
            "Modified",
            vec![public_sym("a1"), public_sym("a2")],
        ));
        packet.changes.push(file_with_symbols(
            "src/b.rs",
            "Modified",
            vec![private_sym("b1")],
        ));
        packet.changes.push(file_with_symbols(
            "src/c.rs",
            "Modified",
            vec![public_sym("c1")],
        ));
        let impact = SemanticImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .unwrap();
        let presence: Vec<&String> = impact
            .reasons
            .iter()
            .filter(|r| r.starts_with("Public API present (prospective):"))
            .collect();
        assert_eq!(presence.len(), 2, "got {:?}", impact.reasons);
        assert!(
            presence.iter().any(|r| {
                *r == "Public API present (prospective): src/a.rs (2 public symbol(s))"
            })
        );
        assert!(
            presence.iter().any(|r| {
                *r == "Public API present (prospective): src/c.rs (1 public symbol(s))"
            })
        );
        assert!(
            impact.reasons.iter().all(|r| !r.contains("src/b.rs")),
            "zero-public file must not appear: {:?}",
            impact.reasons
        );
        assert_eq!(impact.weight, 0);
    }

    #[test]
    fn prospective_keeps_centrality_blast() {
        let mut packet = packet_with_status("Modified", "existing");
        packet.analysis_mode = "prospective".to_string();
        packet.centrality_risks.push(CentralityRisk {
            symbol_name: "existing".to_string(),
            entrypoints_reachable: 5,
        });
        let impact = SemanticImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .unwrap();
        assert!(
            impact
                .reasons
                .iter()
                .any(|r| r.starts_with("High centrality:")),
            "expected High centrality, got {:?}",
            impact.reasons
        );
        assert!(
            impact.reasons.iter().any(|r| {
                r == "Public API present (prospective): src/lib.rs (1 public symbol(s))"
            })
        );
        assert!(
            impact
                .reasons
                .iter()
                .all(|r| !r.starts_with("Public symbol modified:")),
            "got {:?}",
            impact.reasons
        );
        assert_eq!(impact.weight, 15);
    }
}

#[cfg(test)]
mod signature_risk_tests {
    use super::*;
    use crate::impact::packet::SignatureDelta;

    #[test]
    fn shape_change_emits_distinct_reason() {
        let mut packet = ImpactPacket::default();
        packet.signature_deltas.push(SignatureDelta {
            file_path: "src/a.rs".into(),
            symbol_name: "foo".into(),
            previous_signature: "fn foo(a: u32)".into(),
            current_signature: "fn foo(a: u64)".into(),
            change_class: "shape".into(),
        });
        let impact = SemanticImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .unwrap();
        assert!(
            impact
                .reasons
                .iter()
                .any(|r| r.starts_with("Signature changed:")),
            "expected Signature changed reason, got {:?}",
            impact.reasons
        );
        assert!(
            impact
                .reasons
                .iter()
                .all(|r| !r.to_lowercase().contains("no breaking changes")),
            "DoD-9: must never claim 'no breaking changes'"
        );
        assert!(impact.weight >= 30);
        // Distinct from Public symbol modified
        assert!(
            impact.reasons.iter().all(
                |r| !r.starts_with("Public symbol modified") || r.contains("Signature changed")
            ) || impact
                .reasons
                .iter()
                .any(|r| r.starts_with("Signature changed:"))
        );
    }

    #[test]
    fn cosmetic_change_does_not_score() {
        let mut packet = ImpactPacket::default();
        packet.signature_deltas.push(SignatureDelta {
            file_path: "src/a.rs".into(),
            symbol_name: "foo".into(),
            previous_signature: "fn foo(a: u32)".into(),
            current_signature: "fn foo(x: u32)".into(),
            change_class: "cosmetic".into(),
        });
        let impact = SemanticImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .unwrap();
        assert!(
            impact
                .reasons
                .iter()
                .all(|r| !r.starts_with("Signature changed:")),
            "cosmetic must not raise risk"
        );
        assert_eq!(impact.weight, 0);
    }

    #[test]
    fn risk_reasons_never_claim_no_breaking_changes() {
        // Grep-assertable DoD-9 pin: no surface emits "no breaking changes detected".
        let banned = ["no breaking changes", "no breaking change detected"];
        let mut packet = ImpactPacket::default();
        packet.signature_deltas.push(SignatureDelta {
            file_path: "src/a.rs".into(),
            symbol_name: "foo".into(),
            previous_signature: "fn foo()".into(),
            current_signature: "async fn foo()".into(),
            change_class: "shape".into(),
        });
        let impact = SemanticImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .unwrap();
        for reason in &impact.reasons {
            let lower = reason.to_lowercase();
            for b in banned {
                assert!(
                    !lower.contains(b),
                    "banned phrasing {b:?} found in reason: {reason}"
                );
            }
        }
    }
}
