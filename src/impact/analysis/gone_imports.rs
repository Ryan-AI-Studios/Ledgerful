//! A file that imports a file that is gone is broken (0820).

use crate::config::model::Config;
use crate::impact::analysis::ImpactProvider;
use crate::impact::packet::{ImpactPacket, ReasonRole, RiskImpact, RiskLevel, RiskReason};
use crate::policy::rules::Rules;
use miette::Result;

const MAX_REASONS: usize = 5;
/// The kind of the reasons, for the order of a report.
pub(crate) const GONE_IMPORT_KIND: &str = "Imports a file that is gone";

pub struct GoneImportImpactProvider;

impl ImpactProvider for GoneImportImpactProvider {
    fn name(&self) -> &'static str {
        "Gone Import Impact Provider"
    }

    fn analyze(
        &self,
        packet: &ImpactPacket,
        _rules: &Rules,
        _config: &Config,
    ) -> Result<RiskImpact> {
        let found = &packet.change_basis.gone_imports;
        let level = |optional: bool| {
            if optional {
                RiskLevel::Medium
            } else {
                RiskLevel::High
            }
        };
        let mut reasons: Vec<RiskReason> = found
            .iter()
            .take(MAX_REASONS)
            .map(|gone| {
                let (importer, written) = (&gone.importer, &gone.written);
                RiskReason::new(
                    level(gone.optional),
                    format!("{GONE_IMPORT_KIND}: {importer} imports {written}"),
                )
                .with_role(ReasonRole::Code)
                .with_plain(format!("{importer} still imports {written}, which is gone"))
            })
            .collect();
        let rest = found.get(MAX_REASONS..).unwrap_or_default();
        if !rest.is_empty() {
            reasons.push(RiskReason::new(
                level(rest.iter().all(|gone| gone.optional)),
                format!(".. and {} more imports of files that are gone", rest.len()),
            ));
        }
        Ok(RiskImpact { reasons })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::impact::packet::GoneImport;

    #[test]
    fn five_reasons_and_the_number_of_the_others() {
        let mut packet = ImpactPacket::default();
        packet.change_basis.gone_imports = (0..7)
            .map(|i| GoneImport {
                importer: format!("b{i}.js"),
                written: "./a".to_string(),
                optional: false,
                in_change: false,
            })
            .collect();
        let impact = GoneImportImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .expect("reasons");
        let texts = impact.texts();
        assert_eq!(texts.len(), 6);
        assert_eq!(texts[0], "Imports a file that is gone: b0.js imports ./a");
        assert_eq!(texts[5], ".. and 2 more imports of files that are gone");
        assert_eq!(impact.level(), Some(RiskLevel::High));
    }

    #[test]
    fn a_guarded_import_is_medium() {
        let mut packet = ImpactPacket::default();
        packet.change_basis.gone_imports = vec![GoneImport {
            importer: "b.py".to_string(),
            written: "a".to_string(),
            optional: true,
            in_change: false,
        }];
        let impact = GoneImportImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .expect("reasons");
        assert_eq!(impact.level(), Some(RiskLevel::Medium));
    }
}
