use crate::impact::packet::{ImpactPacket, RiskLevel};
use crate::impact::path_class::normalize_path;
use crate::index::symbols::Symbol;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tower_lsp_server::ls_types::{Diagnostic, DiagnosticSeverity, Position, Range};

/// Maps an ImpactPacket to a collection of LSP Diagnostics, grouped by file path.
pub fn map_impact_to_diagnostics(packet: &ImpactPacket) -> HashMap<PathBuf, Vec<Diagnostic>> {
    let mut diagnostics_map: HashMap<PathBuf, Vec<Diagnostic>> = HashMap::new();
    // A saved packet keeps no previous versions, but its reasons name the public
    // symbols that changed or may have. Without reasons nothing is known.
    let judged = !packet.risk_reasons.is_empty() && packet.analysis_mode != "prospective";

    for file in &packet.changes {
        let mut diagnostics = Vec::new();

        // 1. Map file-level risk and status
        // We use informational diagnostics to show the risk level of the change at the top of the file.
        let severity = match packet.risk_level {
            RiskLevel::High => DiagnosticSeverity::ERROR,
            RiskLevel::Medium => DiagnosticSeverity::WARNING,
            RiskLevel::Low => DiagnosticSeverity::INFORMATION,
        };

        if !packet.risk_reasons.is_empty() {
            diagnostics.push(Diagnostic {
                range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                severity: Some(severity),
                code: Some(tower_lsp_server::ls_types::NumberOrString::String(
                    "risk".to_string(),
                )),
                code_description: None,
                source: Some("Ledgerful".to_string()),
                message: format!(
                    "Risk Level: {:?}. Reasons: {}",
                    packet.risk_level,
                    packet.risk_reasons.join(", ")
                ),
                related_information: None,
                tags: None,
                data: None,
            });
        }

        // 2. Map Analysis Warnings
        for warning in &file.analysis_warnings {
            diagnostics.push(Diagnostic {
                range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                severity: Some(DiagnosticSeverity::WARNING),
                code: Some(tower_lsp_server::ls_types::NumberOrString::String(
                    "analysis-warning".to_string(),
                )),
                code_description: None,
                source: Some("Ledgerful".to_string()),
                message: warning.clone(),
                related_information: None,
                tags: None,
                data: None,
            });
        }

        // 3. Map Symbol Issues (Complexity, Visibility)
        if let Some(symbols) = &file.symbols {
            for symbol in symbols {
                // If it's a public symbol modification, that's interesting
                let class = if judged {
                    class_in_reasons(packet, &file.path, symbol)
                } else {
                    Some(visibility_class(symbol))
                };
                if let Some(class) = class.filter(|_| symbol.is_public) {
                    diagnostics.push(Diagnostic {
                        range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                        severity: Some(DiagnosticSeverity::INFORMATION),
                        code: Some(tower_lsp_server::ls_types::NumberOrString::String(
                            "public-change".to_string(),
                        )),
                        code_description: None,
                        source: Some("Ledgerful".to_string()),
                        message: format!("{class} symbol in a changed file: {}", symbol.name),
                        related_information: None,
                        tags: None,
                        data: None,
                    });
                }

                // Map complexity if available
                if let Some(cog) = symbol.cognitive_complexity.filter(|&c| c > 10) {
                    diagnostics.push(Diagnostic {
                        range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                        severity: Some(DiagnosticSeverity::WARNING),
                        code: Some(tower_lsp_server::ls_types::NumberOrString::String(
                            "high-cognitive-complexity".to_string(),
                        )),
                        code_description: None,
                        source: Some("Ledgerful".to_string()),
                        message: format!(
                            "Symbol '{}' has high cognitive complexity: {}",
                            symbol.name, cog
                        ),
                        related_information: None,
                        tags: None,
                        data: None,
                    });
                }
            }
        }

        if !diagnostics.is_empty() {
            diagnostics_map.insert(file.path.clone(), diagnostics);
        }
    }

    // 4. Map Temporal Couplings
    // These could be shown in both files involved.
    for coupling in &packet.temporal_couplings {
        let message = format!(
            "Temporal coupling detected with {}: {:.2}",
            coupling.file_b.display(),
            coupling.score
        );

        let diag = Diagnostic {
            range: Range::new(Position::new(0, 0), Position::new(0, 0)),
            severity: Some(DiagnosticSeverity::HINT),
            code: Some(tower_lsp_server::ls_types::NumberOrString::String(
                "temporal-coupling".to_string(),
            )),
            code_description: None,
            source: Some("Ledgerful".to_string()),
            message,
            related_information: None,
            tags: None,
            data: None,
        };

        diagnostics_map
            .entry(coupling.file_a.clone())
            .or_default()
            .push(diag.clone());

        // Reverse message for the second file
        let mut diag_b = diag;
        diag_b.message = format!(
            "Temporal coupling detected with {}: {:.2}",
            coupling.file_a.display(),
            coupling.score
        );
        diagnostics_map
            .entry(coupling.file_b.clone())
            .or_default()
            .push(diag_b);
    }

    diagnostics_map
}

/// `Public` or `Internal`, as a reason of `impact::analysis::semantic` calls a
/// current symbol of this name. An item that is internal now can be told as
/// public, because it was so before; one that is public is never told as
/// internal, so such a reason means another item of that name. Where several
/// reasons would read the same, they have the qualified name, the file or both
/// (0827).
fn class_in_reasons(packet: &ImpactPacket, path: &Path, symbol: &Symbol) -> Option<&'static str> {
    let place = format!(" in {}", normalize_path(&path.to_string_lossy()));
    let is_this = |told: &str| {
        // Another file stays part of the name, so it does not match.
        let name = told.strip_suffix(&place).unwrap_or(told);
        name == symbol.name || symbol.qualified_name.as_deref() == Some(name)
    };
    let classes: &[&'static str] = if symbol.is_exported() {
        &["Public"]
    } else {
        &["Internal", "Public"]
    };
    classes.iter().copied().find(|class| {
        ["modified", "added", "in a changed file"]
            .iter()
            .any(|verb| {
                let kind = format!("{class} symbol {verb}: ");
                packet
                    .risk_reasons
                    .iter()
                    .any(|reason| reason.strip_prefix(&kind).is_some_and(is_this))
            })
    })
}

fn visibility_class(symbol: &Symbol) -> &'static str {
    if symbol.is_exported() {
        "Public"
    } else {
        "Internal"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::model::Config;
    use crate::impact::analysis::ImpactProvider;
    use crate::impact::analysis::semantic::SemanticImpactProvider;
    use crate::impact::packet::{
        ChangedFile, FileAnalysisStatus, FileBasis, PreviousContent, RiskLevel, SymbolChange,
        SymbolComparison, TemporalCoupling, symbol_id,
    };
    use crate::index::symbols::SymbolKind;
    use crate::policy::rules::Rules;
    use std::collections::BTreeMap;

    #[test]
    fn test_map_impact_to_diagnostics() {
        let mut packet = ImpactPacket {
            risk_level: RiskLevel::High,
            risk_reasons: vec!["Something bad".to_string()],
            ..ImpactPacket::default()
        };

        packet.changes.push(ChangedFile {
            path: PathBuf::from("src/main.rs"),
            status: "Modified".to_string(),
            old_path: None,
            is_staged: true,
            symbols: None,
            imports: None,
            runtime_usage: None,
            analysis_status: FileAnalysisStatus::default(),
            analysis_warnings: vec!["Old API used".to_string()],
            api_routes: Vec::new(),
            data_models: Vec::new(),
            ci_gates: Vec::new(),
        });

        packet.temporal_couplings.push(TemporalCoupling {
            file_a: PathBuf::from("src/main.rs"),
            file_b: PathBuf::from("src/lib.rs"),
            score: 0.85,
        });

        let map = map_impact_to_diagnostics(&packet);

        assert!(map.contains_key(&PathBuf::from("src/main.rs")));
        assert!(map.contains_key(&PathBuf::from("src/lib.rs")));

        let main_diags = &map[&PathBuf::from("src/main.rs")];
        // Risk, Warning, Temporal Coupling = 3
        assert_eq!(main_diags.len(), 3);

        assert!(
            main_diags
                .iter()
                .any(|d| d.message.contains("Risk Level: High"))
        );
        assert!(
            main_diags
                .iter()
                .any(|d| d.message.contains("Old API used"))
        );
        assert!(main_diags.iter().any(|d| {
            d.message
                .contains("Temporal coupling detected with src/lib.rs")
        }));
    }

    fn public(name: &str) -> Symbol {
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

    /// Fails when the wording of the semantic provider and of the note part.
    #[test]
    fn the_reasons_of_the_semantic_provider_keep_the_note() {
        let sym = public("edited");
        for (status, change, verb) in [
            ("Modified", None, "Public symbol in a changed file"),
            ("Added", None, "Public symbol added"),
            (
                "Modified",
                Some(SymbolChange::Modified),
                "Public symbol modified",
            ),
        ] {
            let mut packet = ImpactPacket::default();
            packet.changes.push(ChangedFile {
                path: PathBuf::from("src/lib.rs"),
                status: status.to_string(),
                symbols: Some(vec![sym.clone()]),
                ..ChangedFile::default()
            });
            if let Some(change) = change {
                let comparison = SymbolComparison {
                    symbol_changes: BTreeMap::from([(symbol_id(&sym), change)]),
                    ..SymbolComparison::default()
                };
                packet.change_basis.files = Some(BTreeMap::from([(
                    PathBuf::from("src/lib.rs"),
                    FileBasis {
                        previous: PreviousContent::Unknown,
                        other_on_disk: false,
                        previous_symbols: None,
                        comparison,
                    },
                )]));
            }
            packet.risk_reasons = SemanticImpactProvider
                .analyze(&packet, &Rules::default(), &Config::default())
                .unwrap()
                .texts();
            assert_eq!(packet.risk_reasons, [format!("{verb}: edited")]);

            let map = map_impact_to_diagnostics(&packet);
            assert!(
                map[&PathBuf::from("src/lib.rs")]
                    .iter()
                    .any(|d| d.message == "Public symbol in a changed file: edited"),
                "no note for {verb}"
            );
        }
    }

    #[test]
    fn the_note_uses_the_word_of_the_reason() {
        let mut sym = public("edited");
        sym.metadata.insert(
            crate::index::symbols::META_NARROWED_VISIBILITY.to_string(),
            "true".to_string(),
        );
        let mut packet = ImpactPacket::default();
        packet.changes.push(ChangedFile {
            path: PathBuf::from("src/lib.rs"),
            status: "Added".to_string(),
            symbols: Some(vec![sym]),
            ..ChangedFile::default()
        });
        let provided = SemanticImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .unwrap()
            .texts();
        assert_eq!(provided, ["Internal symbol added: edited"]);
        // The second one was public before; the last two are different items.
        let both = ["Public", "Internal"].map(|class| format!("{class} symbol modified: edited"));
        for (reasons, class) in [
            (provided, "Internal"),
            (vec![both[0].clone()], "Public"),
            (both.to_vec(), "Internal"),
        ] {
            let reason = reasons.join(", ");
            packet.risk_reasons = reasons;
            let map = map_impact_to_diagnostics(&packet);
            assert!(
                map[&PathBuf::from("src/lib.rs")]
                    .iter()
                    .any(|d| d.message == format!("{class} symbol in a changed file: edited")),
                "no {class} note for {reason}"
            );
        }
    }

    #[test]
    fn only_the_public_symbols_that_a_reason_names_get_a_note() {
        let mut packet = ImpactPacket {
            risk_reasons: vec!["Public symbol modified: edited".to_string()],
            ..ImpactPacket::default()
        };
        packet.changes.push(ChangedFile {
            path: PathBuf::from("src/lib.rs"),
            status: "Modified".to_string(),
            symbols: Some(vec![public("edit"), public("edited")]),
            ..ChangedFile::default()
        });
        let notes = |packet: &ImpactPacket| -> Vec<String> {
            map_impact_to_diagnostics(packet)[&PathBuf::from("src/lib.rs")]
                .iter()
                .filter(|d| d.message.starts_with("Public symbol in a changed file:"))
                .map(|d| d.message.clone())
                .collect()
        };

        assert_eq!(notes(&packet), ["Public symbol in a changed file: edited"]);

        // Reasons that were told apart name the file or the qualified name.
        for (reason, expected) in [
            ("Public symbol modified: edited in src/lib.rs", 1),
            ("Public symbol modified: edited in src/other.rs", 0),
            ("Public symbol modified: Kit.edited", 1),
            ("Public symbol modified: Sub.edited in src/lib.rs", 0),
        ] {
            packet.risk_reasons = vec![reason.to_string()];
            if let Some(symbols) = &mut packet.changes[0].symbols {
                symbols[1].qualified_name = Some("Kit.edited".to_string());
            }
            assert_eq!(notes(&packet).len(), expected, "{reason}");
        }

        // A quoted method name can hold the same word.
        for (reason, expected) in [
            ("Public symbol modified: a in b", 1),
            ("Public symbol modified: a in b in src/lib.rs", 1),
            ("Public symbol modified: a", 0),
        ] {
            packet.risk_reasons = vec![reason.to_string()];
            if let Some(symbols) = &mut packet.changes[0].symbols {
                symbols[1].name = "a in b".to_string();
            }
            assert_eq!(notes(&packet).len(), expected, "{reason}");
        }

        // A snapshot without an analysis knows nothing: every one is listed.
        packet.risk_reasons.clear();
        assert_eq!(notes(&packet).len(), 2);
    }
}
