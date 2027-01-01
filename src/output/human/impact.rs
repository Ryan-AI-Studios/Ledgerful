use crate::impact::packet::{BlastRadius, ImpactPacket, RiskLevel, TemporalCoupling};
use crate::observability::signal::{ObservabilitySignal, SignalSeverity};
use crate::output::table::{apply_table_style, resolve_table_style};
use comfy_table::{Cell, Color, Table};
use owo_colors::{OwoColorize, Stream, Style};

/// Restore copy for a non-zero demoted count. `pathMode=all` names directory
/// partners. Any other mode names governance and changelog pairs. Directory
/// partners do not come back with `--include-governance`.
pub(crate) fn demoted_temporal_sentence(path_mode: &str, count: u32) -> Option<String> {
    if count == 0 {
        return None;
    }
    if path_mode == "all" {
        Some(format!(
            "{count} directory temporal partner(s) excluded from the default list (--include-governance does not restore them)"
        ))
    } else {
        Some(format!(
            "{count} temporal coupling(s) excluded from default risk (governance and changelog pairs restore with --include-governance; directory partners do not)"
        ))
    }
}

/// How many reasons, and routes, the text lists before it counts the rest.
const REASONS_SHOWN: usize = 8;
const FLOWS_SHOWN: usize = 8;
/// A longer reason is cut; `--json` has it whole.
const REASON_MAX_BYTES: usize = 200;

/// The risk reasons in the order of the report, at most `limit`, and the number
/// of the rest.
fn reason_lines(reasons: &[String], limit: usize) -> Vec<String> {
    if reasons.is_empty() {
        return Vec::new();
    }
    let mut lines = vec!["  Risk reasons:".to_string()];
    for reason in reasons.iter().take(limit) {
        lines.push(format!("    - {}", one_safe_line(reason)));
    }
    if reasons.len() > limit {
        lines.push(format!(
            "    … and {} more (--json lists all)",
            reasons.len() - limit
        ));
    }
    lines
}

/// A reason holds names and paths of the project: a control character prints as
/// its `escape_default` form, so that it cannot forge a line or move the cursor.
fn one_safe_line(text: &str) -> String {
    let mut line = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
            line.extend(ch.escape_default());
        } else {
            line.push(ch);
        }
    }
    crate::util::text::shorten(&line, REASON_MAX_BYTES)
}

/// What stands for the routes that the text does not list. `listed` is how many
/// the report holds: when it is `capped`, `--json` does not have them all either.
fn more_flows_line(listed: usize, total: usize, capped: bool) -> Option<String> {
    if listed <= FLOWS_SHOWN {
        return None;
    }
    Some(if capped {
        format!(
            "  … and {} more (impact --json lists only {listed} of {total})",
            total.saturating_sub(FLOWS_SHOWN)
        )
    } else {
        format!(
            "  … and {} more (full list: impact --json)",
            listed - FLOWS_SHOWN
        )
    })
}

pub fn print_impact_summary(packet: &ImpactPacket) {
    print_impact_summary_with_full(packet, false);
}

pub fn print_impact_summary_with_full(packet: &ImpactPacket, full: bool) {
    println!(
        "\n{}",
        "Change Impact Analysis"
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().bold().underline()))
    );

    let risk_color = match packet.risk_level {
        RiskLevel::High => Color::Red,
        RiskLevel::Medium => Color::Yellow,
        RiskLevel::Low => Color::Green,
    };

    let mut risk_table = Table::new();
    apply_table_style(&mut risk_table, resolve_table_style());
    risk_table.add_row(vec![
        Cell::new("OVERALL RISK"),
        Cell::new(format!("{:?}", packet.risk_level).to_uppercase()).fg(risk_color),
    ]);
    println!("{risk_table}");
    let limit = if full { usize::MAX } else { REASONS_SHOWN };
    for line in reason_lines(&packet.risk_reasons, limit) {
        println!("{line}");
    }

    // 0173 honesty: demoted count + modes before deep temporal table.
    println!(
        "  pathMode={}  demotedTemporal={}  analysisMode={}",
        packet.path_mode, packet.demoted_temporal_count, packet.analysis_mode
    );
    if let Some(sentence) =
        demoted_temporal_sentence(&packet.path_mode, packet.demoted_temporal_count)
    {
        println!("  {sentence}");
    }
    if let Some(line) = crate::impact::scope::scope_note_line(packet.scope_note.as_deref()) {
        println!("{line}");
    }

    let docs_mode = packet.glossary.is_some();
    if docs_mode {
        println!(
            "\n{}",
            crate::impact::lead::format_actionable_section(packet)
        );
    }

    if !packet.hotspots.is_empty() {
        super::print_hotspots(&packet.hotspots);
    }

    if let Some(ref blast) = packet.blast_radius
        && !blast.is_empty_for_serde()
    {
        print_structural_blast(blast);
    }

    if !packet.temporal_couplings.is_empty() {
        if docs_mode && !full {
            let remaining = crate::impact::lead::remaining_coupling_count(packet);
            if remaining > 0 {
                println!(
                    "\n{}",
                    crate::impact::lead::format_more_couplings_line(remaining)
                );
            }
        } else {
            print_temporal_couplings(&packet.temporal_couplings);
        }
    }

    if !packet.observability.is_empty() {
        print_observability_signals(&packet.observability);
    }

    if let Some(ref gaps) = packet.test_gaps {
        println!(
            "\nTest gaps: {} (mapped={}, fileMapped={}, unmapped={})",
            gaps.status.as_str(),
            gaps.mapped_count,
            gaps.file_mapped_count,
            gaps.unmapped_count
        );
        if gaps.unmapped_count > 0 {
            eprintln!(
                "warning: {} changed source symbol(s) lack structural test mapping",
                gaps.unmapped_count
            );
        }
    }

    if let Some(ref flows) = packet.affected_flows {
        use crate::impact::enrichment::affected_flows::AffectedFlowsStatus;
        println!(
            "\n{}",
            "Affected HTTP flows (registered routes — not CRG call-chain traces)"
                .if_supports_color(Stream::Stdout, |s| s.style(Style::new().bold().underline()))
        );
        println!(
            "  Status: {}  flowCount={}{}",
            flows.status.as_str(),
            flows.flow_count,
            if flows.flow_capped {
                format!(" (capped; total={})", flows.flow_total)
            } else {
                String::new()
            }
        );
        if flows.status == AffectedFlowsStatus::Incomplete {
            println!("  Routes may be missing; `ledgerful index --incremental` rebuilds them");
        }
        if flows.status == AffectedFlowsStatus::Available && flows.flow_count == 0 {
            println!("  No registered HTTP flows touched by this change set");
        } else {
            for flow in flows.flows.iter().take(FLOWS_SHOWN) {
                let handler = flow.handler_symbol_name.as_deref().unwrap_or("-");
                println!(
                    "  - {} {}  [{}]  ({})",
                    flow.method,
                    crate::impact::packet::route_address(
                        &flow.framework,
                        flow.mount_prefix.as_deref(),
                        &flow.path_pattern
                    ),
                    flow.framework,
                    handler
                );
            }
            if let Some(line) =
                more_flows_line(flows.flows.len(), flows.flow_total, flows.flow_capped)
            {
                println!("{line}");
            }
        }
    }
}

pub fn print_impact_brief(packet: &ImpactPacket) {
    let risk = format!("{:?}", packet.risk_level).to_uppercase();
    match packet.risk_level {
        RiskLevel::High => println!(
            "Impact Analysis: Risk is {}",
            risk.if_supports_color(Stream::Stdout, |s| s.style(Style::new().red().bold()))
        ),
        RiskLevel::Medium => println!(
            "Impact Analysis: Risk is {}",
            risk.if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold()))
        ),
        RiskLevel::Low => println!(
            "Impact Analysis: Risk is {}",
            risk.if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold()))
        ),
    }
    // 0173 honesty header: demoted temporal + modes before deep tables.
    if packet.demoted_temporal_count > 0 || packet.path_mode != "code" {
        println!(
            "  pathMode={}  demotedTemporal={}  analysisMode={}",
            packet.path_mode, packet.demoted_temporal_count, packet.analysis_mode
        );
    } else if packet.analysis_mode != "working_tree" {
        println!("  analysisMode={}", packet.analysis_mode);
    }
    if let Some(sentence) =
        demoted_temporal_sentence(&packet.path_mode, packet.demoted_temporal_count)
    {
        println!("  {sentence}");
    }
    if let Some(line) = crate::impact::scope::scope_note_line(packet.scope_note.as_deref()) {
        println!("{line}");
    }
    if packet.glossary.is_some() {
        println!("{}", crate::impact::lead::format_actionable_section(packet));
    }
    if let Some(ref blast) = packet.blast_radius
        && !blast.edges.is_empty()
    {
        let s = &blast.confidence_summary;
        let mut tier = format!("scipBound={} resolved={}", s.scip_bound, s.resolved);
        if s.ambiguous > 0 {
            tier.push_str(&format!(" ambiguous={}", s.ambiguous));
        }
        println!(
            "  Structural blast: {} edge(s), {} must-touch file(s) (depth {}; {tier})",
            blast.edges.len(),
            blast.must_touch_files.len(),
            blast.depth_applied
        );
    }
    if let Some(ref gaps) = packet.test_gaps
        && gaps.unmapped_count > 0
    {
        eprintln!(
            "warning: {} changed source symbol(s) lack structural test mapping",
            gaps.unmapped_count
        );
    }
    if let Some(ref flows) = packet.affected_flows {
        use crate::impact::enrichment::affected_flows::AffectedFlowsStatus;
        if flows.status == AffectedFlowsStatus::Available && flows.flow_count > 0 {
            println!("  flows={}", flows.flow_count);
        }
    }
}

/// Structural call-graph blast (≠ deploy high-blast resources).
fn print_structural_blast(blast: &BlastRadius) {
    println!(
        "\n{}",
        "Structural blast radius (call graph — not deploy high-blast resources)"
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().bold().underline()))
    );
    println!(
        "  Depth applied: {} (requested {})",
        blast.depth_applied, blast.depth_requested
    );

    let s = &blast.confidence_summary;
    if s.total > 0 || !blast.edges.is_empty() {
        println!(
            "  Confidence: scipBound={} resolved={} ambiguous={} unresolved={} capped={} unknown={} expandable={} total={}",
            s.scip_bound,
            s.resolved,
            s.ambiguous,
            s.unresolved,
            s.capped,
            s.unknown,
            s.expandable,
            if s.total > 0 {
                s.total
            } else {
                blast.edges.len()
            }
        );
    }

    if !blast.must_touch_files.is_empty() {
        println!("  Must-touch files:");
        for path in blast.must_touch_files.iter().take(20) {
            println!("    - {path}");
        }
        if blast.must_touch_files.len() > 20 {
            println!(
                "    … and {} more (full list: impact --json)",
                blast.must_touch_files.len() - 20
            );
        }
    }

    if !blast.edges.is_empty() {
        println!("  Top callers (hop · status · evidence):");
        for edge in blast.edges.iter().take(15) {
            let evidence = if edge.evidence.is_empty() {
                "-"
            } else {
                edge.evidence.as_str()
            };
            println!(
                "    - hop{} {}@{} → {}  [{} {}]",
                edge.hop,
                edge.from_symbol,
                edge.from_file,
                edge.to_symbol,
                edge.resolution_status,
                evidence
            );
        }
        if blast.edges.len() > 15 {
            println!(
                "    … and {} more edges (full edges: impact --json)",
                blast.edges.len() - 15
            );
        }
    }

    if !blast.honesty_notes.is_empty() {
        println!("  Notes:");
        for note in &blast.honesty_notes {
            println!("    - {note}");
        }
    }
}

fn print_temporal_couplings(couplings: &[TemporalCoupling]) {
    println!(
        "\n{}",
        "Temporal Couplings (>70% co-change)".if_supports_color(Stream::Stdout, |s| s.bold())
    );
    let mut table = Table::new();
    apply_table_style(&mut table, resolve_table_style());
    table.set_header(vec!["Strength", "File A", "File B"]);

    for c in couplings {
        table.add_row(vec![
            Cell::new(format!("{:.0}%", c.score * 100.0)),
            Cell::new(c.file_a.display().to_string()),
            Cell::new(c.file_b.display().to_string()),
        ]);
    }
    println!("{table}");
}

fn print_observability_signals(signals: &[ObservabilitySignal]) {
    println!(
        "\n{}",
        "Observability Signals".if_supports_color(Stream::Stdout, |s| s.bold())
    );
    let mut table = Table::new();
    apply_table_style(&mut table, resolve_table_style());
    table.set_header(vec!["Source", "Severity", "Signal"]);

    for signal in signals {
        let sev = match signal.severity {
            SignalSeverity::Critical => "CRITICAL"
                .if_supports_color(Stream::Stdout, |s| s.red())
                .to_string(),
            SignalSeverity::Warning => "WARN"
                .if_supports_color(Stream::Stdout, |s| s.yellow())
                .to_string(),
            SignalSeverity::Normal => "NORMAL"
                .if_supports_color(Stream::Stdout, |s| s.blue())
                .to_string(),
        };
        table.add_row(vec![
            Cell::new(signal.source.clone()),
            Cell::new(sev),
            Cell::new(signal.signal_label.clone()),
        ]);
    }
    println!("{table}");
}

#[cfg(test)]
mod sentence_tests {
    use super::{demoted_temporal_sentence, more_flows_line, reason_lines};

    #[test]
    fn reasons_are_listed_in_order_with_the_number_of_the_rest() {
        let reasons: Vec<String> = (1..=5).map(|n| format!("reason {n}")).collect();
        assert_eq!(
            reason_lines(&reasons, 3),
            [
                "  Risk reasons:",
                "    - reason 1",
                "    - reason 2",
                "    - reason 3",
                "    … and 2 more (--json lists all)",
            ]
        );
        // All fit: nothing is counted. Without reasons there is no heading.
        assert_eq!(reason_lines(&reasons, 5).len(), 6);
        assert!(reason_lines(&[], 5).is_empty());
    }

    #[test]
    fn a_reason_stays_one_short_line() {
        let forged = vec!["a\nOVERALL RISK\u{1b}[2J".to_string()];
        assert_eq!(
            reason_lines(&forged, 1)[1],
            "    - a\\nOVERALL RISK\\u{1b}[2J"
        );
        let long = vec!["é".repeat(400)];
        let line = &reason_lines(&long, 1)[1];
        assert!(line.len() <= 206 && line.ends_with("..."), "{line}");
    }

    #[test]
    fn the_full_list_is_named_only_where_json_has_it() {
        assert_eq!(more_flows_line(8, 8, false), None);
        assert_eq!(
            more_flows_line(10, 10, false).as_deref(),
            Some("  … and 2 more (full list: impact --json)")
        );
        assert_eq!(
            more_flows_line(20, 25, true).as_deref(),
            Some("  … and 17 more (impact --json lists only 20 of 25)")
        );
    }

    #[test]
    fn path_mode_all_uses_the_directory_sentence() {
        let sentence = demoted_temporal_sentence("all", 1).expect("count > 0");
        assert_eq!(
            sentence,
            "1 directory temporal partner(s) excluded from the default list (--include-governance does not restore them)"
        );
        let code = demoted_temporal_sentence("code", 2).expect("count > 0");
        assert_eq!(
            code,
            "2 temporal coupling(s) excluded from default risk (governance and changelog pairs restore with --include-governance; directory partners do not)"
        );
        assert!(demoted_temporal_sentence("all", 0).is_none());
    }
}
