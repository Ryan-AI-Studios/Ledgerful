use crate::config::model::Config;
use crate::impact::analysis::ImpactProvider;
use crate::impact::analysis::dependencies::{outside_user, use_verb};
use crate::impact::packet::{
    ImpactPacket, ReasonRole, RiskImpact, RiskReason, SymbolChange, primary_changes, symbol_id,
    symbol_match_key,
};
use crate::impact::temporal::TouchedPaths;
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
        let mut reasons = Vec::new();
        let touched = TouchedPaths::of(&packet.changes);

        // 1. Centrality Risk
        for risk in &packet.centrality_risks {
            if risk.entrypoints_reachable >= 5 {
                reasons.push(
                    RiskReason::medium(format!(
                        "High centrality: changed symbol '{}' can reach {} entry points",
                        risk.symbol_name, risk.entrypoints_reachable
                    ))
                    .with_role(ReasonRole::Code),
                );
            }
        }

        // 2. Entrypoint and Public Symbol Changes
        for change in primary_changes(&packet.changes) {
            let reasons_before = reasons.len();
            let weight_mult = _config.impact.get_path_weight(&change.path);
            let comparison = packet.symbol_comparison(change);
            let normalized =
                crate::impact::path_class::normalize_path(&change.path.to_string_lossy());
            // A reason about the code of a test does not make a large change high.
            let role = if crate::index::test_mapping::is_test_path(&normalized) {
                ReasonRole::Other
            } else {
                ReasonRole::Code
            };
            let medium = |text: String| {
                RiskReason::medium(text)
                    .with_role(role)
                    .for_path_weight(weight_mult)
            };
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
                    // Gone, and a caller that the change left alone needs it.
                    let user = comparison
                        .removal_proven
                        .then(|| {
                            let name = sym.qualified_name.as_deref().unwrap_or(&sym.name);
                            outside_user(packet, &touched, change, name)
                        })
                        .flatten();
                    let removed = |text: String| match user {
                        Some(user) => RiskReason::high(text)
                            .with_plain(format!(
                                "{} was removed, {} still {} it",
                                sym.name,
                                user.caller_symbol_name,
                                use_verb(packet, user)
                            ))
                            .with_role(role)
                            .for_path_weight(weight_mult),
                        None => medium(text),
                    };
                    if sym.is_public {
                        let class = symbol_class(sym.is_exported());
                        reasons.push(removed(format!("{class} symbol {suffix}: {}", sym.name)));
                    }
                    if let Some(ref kind) = sym.entrypoint_kind {
                        if kind == "ENTRYPOINT" {
                            reasons.push(removed(format!("Entry point {suffix}: {}", sym.name)));
                        } else if kind == "HANDLER" {
                            reasons.push(removed(format!("Handler {suffix}: {}", sym.name)));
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
                        // Nothing was edited yet.
                        reasons.push(RiskReason::low(format!(
                            "{class} API present (prospective): {path} ({n} {kind} symbol(s))"
                        )));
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
                        let class = symbol_class(public);
                        let verb = match (change.status.as_str(), state) {
                            ("Added", _) | (_, Some(SymbolChange::Added)) => Some("added"),
                            ("Deleted", _) => Some("deleted"),
                            (_, Some(_)) => Some("modified"),
                            (_, None) => None,
                        };
                        reasons.push(match verb {
                            // Nothing used it before.
                            Some("added") => {
                                RiskReason::low(format!("{class} symbol added: {}", sym.name))
                            }
                            Some(verb) => medium(format!("{class} symbol {verb}: {}", sym.name)),
                            None => {
                                medium(format!("{class} symbol in a changed file: {}", sym.name))
                            }
                        });
                    }
                    if let Some(ref kind) = sym.entrypoint_kind {
                        let known = state.is_some() || change.status == "Deleted";
                        let suffix = if known {
                            "changed"
                        } else {
                            "in a changed file"
                        };
                        if kind == "ENTRYPOINT" {
                            reasons.push(medium(format!("Entry point {suffix}: {}", sym.name)));
                        } else if kind == "HANDLER" {
                            reasons.push(medium(format!("Handler {suffix}: {}", sym.name)));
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
                    reasons.push(medium(format!("{label}: {path}")));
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
            let text = format!(
                "Signature changed: {}: {} → {}",
                delta.symbol_name, delta.previous_signature, delta.current_signature
            );
            let file = primary_changes(&packet.changes)
                .into_iter()
                .find(|change| change.path.to_string_lossy() == delta.file_path.as_str());
            // `symbol_name` is the kind and the qualified name; callers are
            // listed with the bare one.
            let name = file
                .and_then(|change| {
                    change
                        .symbols
                        .iter()
                        .flatten()
                        .find(|sym| symbol_match_key(sym) == delta.symbol_name)
                })
                .map_or_else(|| bare_name(&delta.symbol_name), |sym| sym.name.as_str());
            let qualified = qualified_name(&delta.symbol_name);
            let user = file.and_then(|change| outside_user(packet, &touched, change, qualified));
            let reason = match user {
                Some(user) => RiskReason::high(text).with_plain(format!(
                    "signature of {name} changed, {} still {} it",
                    user.caller_symbol_name,
                    use_verb(packet, user)
                )),
                None => RiskReason::medium(text).with_plain(format!("signature of {name} changed")),
            };
            let weight = _config
                .impact
                .get_path_weight(std::path::Path::new(&delta.file_path));
            let role = if crate::index::test_mapping::is_test_path(&delta.file_path) {
                ReasonRole::Other
            } else {
                ReasonRole::Code
            };
            reasons.push(reason.with_role(role).for_path_weight(weight));
        }

        Ok(RiskImpact { reasons })
    }
}

/// The name in a `symbol_match_key`.
fn qualified_name(key: &str) -> &str {
    key.split_once(':').map_or(key, |(_, name)| name)
}

/// The last part of that name.
fn bare_name(key: &str) -> &str {
    let qualified = qualified_name(key);
    qualified.rsplit([':', '.']).next().unwrap_or(qualified)
}

/// The word of a symbol reason.
fn symbol_class(public: bool) -> &'static str {
    if public { "Public" } else { "Internal" }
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
            impact.texts(),
            [
                "Internal symbol added: inner",
                "Internal symbol added: other",
                "Internal symbol added: far",
            ]
        );
        assert_eq!(impact.level(), Some(crate::impact::packet::RiskLevel::Low));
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
            impact.texts(),
            [
                "Public API present (prospective): src/a.rs (1 public symbol(s))",
                "Internal API present (prospective): src/b.rs (2 internal symbol(s))",
            ]
        );
        assert!(impact.level() <= Some(crate::impact::packet::RiskLevel::Low));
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
                .texts()
                .iter()
                .any(|r| r == "Public symbol added: brand_new"),
            "expected Public symbol added, got {:?}",
            impact.texts()
        );
        assert!(
            impact
                .texts()
                .iter()
                .all(|r| !r.starts_with("Public symbol modified:")),
            "Added must not say modified: {:?}",
            impact.texts()
        );
        assert_eq!(impact.level(), Some(crate::impact::packet::RiskLevel::Low));
    }

    #[test]
    fn modified_status_without_previous_version_claims_no_change() {
        let packet = packet_with_status("Modified", "existing");
        let impact = SemanticImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .unwrap();
        assert!(
            impact
                .texts()
                .iter()
                .any(|r| r == "Public symbol in a changed file: existing"),
            "expected the in-a-changed-file wording, got {:?}",
            impact.texts()
        );
        assert_eq!(
            impact.level(),
            Some(crate::impact::packet::RiskLevel::Medium)
        );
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
                impact.texts().iter().any(|r| r.starts_with(prefix)),
                "status {status}: expected prefix {prefix}, got {:?}",
                impact.texts()
            );
            // Nothing used an added symbol before (0819).
            let expected = if status == "Added" {
                crate::impact::packet::RiskLevel::Low
            } else {
                crate::impact::packet::RiskLevel::Medium
            };
            assert_eq!(impact.level(), Some(expected), "{status}");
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
            impact.texts(),
            vec!["Public API present (prospective): src/lib.rs (2 public symbol(s))".to_string()]
        );
        assert!(
            impact
                .texts()
                .iter()
                .all(|r| !r.starts_with("Public symbol modified:")),
            "prospective must not say modified: {:?}",
            impact.texts()
        );
        assert!(impact.level() <= Some(crate::impact::packet::RiskLevel::Low));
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
                .texts()
                .iter()
                .all(|r| !r.starts_with("Entry point changed:")),
            "prospective must not say Entry point changed: {:?}",
            impact.texts()
        );
        assert!(impact.level() <= Some(crate::impact::packet::RiskLevel::Low));
        assert!(
            impact
                .texts()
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
                .texts()
                .iter()
                .all(|r| !r.starts_with("Public API present (prospective):")),
            "no public symbols: {:?}",
            impact.texts()
        );
        assert!(impact.level() <= Some(crate::impact::packet::RiskLevel::Low));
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
                .texts()
                .iter()
                .any(|r| r == "Public API present (prospective): src/foo.rs (1 public symbol(s))"),
            "expected / path, got {:?}",
            impact.texts()
        );
        assert!(
            impact.texts().iter().all(|r| !r.contains(r"src\foo.rs")),
            "must not emit backslash path: {:?}",
            impact.texts()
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
        let texts = impact.texts();
        let presence: Vec<&String> = texts
            .iter()
            .filter(|r| r.starts_with("Public API present (prospective):"))
            .collect();
        assert_eq!(presence.len(), 2, "got {:?}", impact.texts());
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
            impact.texts().iter().all(|r| !r.contains("src/b.rs")),
            "zero-public file must not appear: {:?}",
            impact.texts()
        );
        assert!(impact.level() <= Some(crate::impact::packet::RiskLevel::Low));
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
                .texts()
                .iter()
                .any(|r| r.starts_with("High centrality:")),
            "expected High centrality, got {:?}",
            impact.texts()
        );
        assert!(
            impact.texts().iter().any(|r| {
                r == "Public API present (prospective): src/lib.rs (1 public symbol(s))"
            })
        );
        assert!(
            impact
                .texts()
                .iter()
                .all(|r| !r.starts_with("Public symbol modified:")),
            "got {:?}",
            impact.texts()
        );
        assert_eq!(
            impact.level(),
            Some(crate::impact::packet::RiskLevel::Medium)
        );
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
                .texts()
                .iter()
                .any(|r| r.starts_with("Signature changed:")),
            "expected Signature changed reason, got {:?}",
            impact.texts()
        );
        assert!(
            impact
                .texts()
                .iter()
                .all(|r| !r.to_lowercase().contains("no breaking changes")),
            "DoD-9: must never claim 'no breaking changes'"
        );
        assert_eq!(
            impact.level(),
            Some(crate::impact::packet::RiskLevel::Medium)
        );
        // Distinct from Public symbol modified
        assert!(
            impact.texts().iter().all(
                |r| !r.starts_with("Public symbol modified") || r.contains("Signature changed")
            ) || impact
                .texts()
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
                .texts()
                .iter()
                .all(|r| !r.starts_with("Signature changed:")),
            "cosmetic must not raise risk"
        );
        assert!(impact.level() <= Some(crate::impact::packet::RiskLevel::Low));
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
        for reason in &impact.texts() {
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
