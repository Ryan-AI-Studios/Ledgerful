use crate::impact::enrichment::edge_confidence::{
    ConfidenceClass, EdgeConfidenceSummary, confidence_class,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// One evidence-tagged call-graph edge in the structural blast radius.
///
/// Direction `caller` means `from_*` calls `to_*` (reverse callers of seeds at hop 1).
/// Direction `callee` means `from_*` calls into a seed's callee (optional forward).
/// Evidence `value:` means `from_*` hands `to_*` over by name and does not call it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BlastEdge {
    pub hop: u32,
    pub direction: String,
    pub from_symbol: String,
    pub from_file: String,
    pub to_symbol: String,
    pub to_file: String,
    pub resolution_status: String,
    pub evidence: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    /// Whether this edge's far node may seed hop N+1 (high-confidence discovery).
    pub expandable: bool,
    /// Product confidence class (pure function of `resolution_status` + `evidence`).
    /// Always present when edge is **serialized**. JSON key: `confidenceClass`.
    /// `#[serde(default)]` keeps pre-0117 snapshots loadable; call
    /// [`BlastEdge::hydrate_confidence_class`] / [`BlastRadius::hydrate_confidence`]
    /// after deserialize to recompute from status+evidence.
    #[serde(default)]
    pub confidence_class: ConfidenceClass,
    /// Index row of `to_symbol`. Two symbols of a file can have one name. Lives
    /// for one run only.
    #[serde(skip)]
    pub callee_id: Option<i64>,
    /// First line of `from_symbol`, when the index has it. Lives for one run
    /// only.
    #[serde(skip)]
    pub from_line: Option<u32>,
    /// A direct call of an edited, removed or uncompared symbol, when the change
    /// was compared with the previous version. Lives for one run only.
    #[serde(skip)]
    pub to_edited: bool,
}

impl BlastEdge {
    /// Whether the call is bound to one symbol.
    pub(crate) fn is_sure(&self) -> bool {
        matches!(
            self.confidence_class,
            ConfidenceClass::ScipBound | ConfidenceClass::Resolved
        )
    }

    /// Recompute `confidence_class` from `resolution_status` + `evidence`.
    pub fn hydrate_confidence_class(&mut self) {
        self.confidence_class = confidence_class(&self.resolution_status, &self.evidence);
    }
}

impl Eq for BlastEdge {}

impl PartialOrd for BlastEdge {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for BlastEdge {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // confidence_class is intentionally omitted: it is a pure function of
        // resolution_status + evidence, which are already ordered below.
        self.hop
            .cmp(&other.hop)
            .then_with(|| self.direction.cmp(&other.direction))
            .then_with(|| self.from_file.cmp(&other.from_file))
            .then_with(|| self.from_symbol.cmp(&other.from_symbol))
            .then_with(|| self.to_file.cmp(&other.to_file))
            .then_with(|| self.to_symbol.cmp(&other.to_symbol))
            .then_with(|| self.resolution_status.cmp(&other.resolution_status))
            .then_with(|| self.evidence.cmp(&other.evidence))
    }
}

/// The strongest link by which a file uses a symbol of the blast radius.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FileLink<'a> {
    pub edge: &'a BlastEdge,
    /// Further links of the same file.
    pub more: usize,
}

/// How a file uses a symbol outside any function, such as in a test block. No
/// symbol is the caller, so it is no edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutsideUse {
    pub symbol: String,
    /// The line of the use itself.
    pub line: Option<u32>,
    /// Further symbols that the file uses so.
    pub more: usize,
}

/// Smaller is stronger: a direct call of a changed symbol, a sure link, a lower
/// hop. The names make the choice the same in every run.
fn link_strength(edge: &BlastEdge) -> impl Ord + '_ {
    (
        !edge.to_edited,
        !edge.is_sure(),
        edge.hop,
        std::cmp::Reverse(edge.confidence_class.collapse_priority()),
        (&edge.to_file, &edge.to_symbol),
        (&edge.from_symbol, edge.from_line),
    )
}

/// Bounded structural blast radius (call-graph punchlist).
///
/// JSON key: `blastRadius`. This is **not** deploy `highBlastResources`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct BlastRadius {
    pub depth_requested: u32,
    pub depth_applied: u32,
    #[serde(default)]
    pub edges: Vec<BlastEdge>,
    #[serde(default)]
    pub must_touch_files: Vec<String>,
    #[serde(default)]
    pub must_touch_symbols: Vec<String>,
    #[serde(default)]
    pub test_hints: Vec<String>,
    #[serde(default)]
    pub honesty_notes: Vec<String>,
    /// Aggregate edge confidence class counts. Always present when blast is
    /// serialized (may be all zeros). JSON key: `confidenceSummary`.
    #[serde(default)]
    pub confidence_summary: EdgeConfidenceSummary,
    /// Files with a call to an edited or uncompared symbol; empty when nothing was
    /// compared. Lives for one run only.
    #[serde(skip)]
    pub priority_files: BTreeSet<String>,
    /// The files that use a seed outside any function, each with one use, of an
    /// edited symbol when there is one. Lives for one run only.
    #[serde(skip)]
    pub outside_uses: BTreeMap<String, OutsideUse>,
}

impl BlastRadius {
    /// The strongest link of each file that calls a symbol of `edges`.
    pub(crate) fn file_links(&self) -> BTreeMap<String, FileLink<'_>> {
        let mut by_file: BTreeMap<String, Vec<&BlastEdge>> = BTreeMap::new();
        for edge in &self.edges {
            by_file
                .entry(edge.from_file.replace('\\', "/"))
                .or_default()
                .push(edge);
        }
        by_file
            .into_iter()
            .filter_map(|(file, edges)| {
                let edge = edges.iter().copied().min_by_key(|&e| link_strength(e))?;
                // A cycle can list one call at two hops.
                let links: BTreeSet<_> = edges
                    .iter()
                    .map(|e| (&e.from_symbol, e.from_line, &e.to_file, &e.to_symbol))
                    .collect();
                let more = links.len().saturating_sub(1);
                Some((file, FileLink { edge, more }))
            })
            .collect()
    }

    /// `must_touch_files` in the order to read them: `priority_files` first,
    /// then sure links before others, then the lower hop, then the path.
    ///
    /// A use outside any function is stored only when it is sure, so it counts
    /// as a sure direct one. Any other file without an edge does so when it is
    /// one of `priority_files`, and goes last otherwise.
    pub(crate) fn read_order(&self) -> Vec<String> {
        let mut files: Vec<String> = self
            .must_touch_files
            .iter()
            .map(|path| path.replace('\\', "/"))
            .collect();
        files.sort_unstable();
        files.dedup();
        let links = self.file_links();
        // Stable: the path order stays within a group.
        files.sort_by_key(|path| {
            let priority = self.priority_files.contains(path);
            let (sure, hop) = match links.get(path) {
                _ if self.outside_uses.contains_key(path) => (true, 1),
                Some(link) => (link.edge.is_sure(), link.edge.hop),
                None if priority => (true, 1),
                None => (false, u32::MAX),
            };
            (!priority, !sure, hop)
        });
        files
    }

    /// True when the section has nothing useful to emit (quiet packets stay small).
    /// Zero-only `confidence_summary` does not keep an otherwise-empty blast alive.
    pub fn is_empty_for_serde(&self) -> bool {
        self.edges.is_empty()
            && self.must_touch_files.is_empty()
            && self.must_touch_symbols.is_empty()
            && self.test_hints.is_empty()
            && self.honesty_notes.is_empty()
    }

    /// Hydrate per-edge classes and rebuild summary after loading a legacy packet
    /// that may lack `confidenceClass` / `confidenceSummary`.
    pub fn hydrate_confidence(&mut self) {
        for edge in &mut self.edges {
            edge.hydrate_confidence_class();
        }
        self.confidence_summary = EdgeConfidenceSummary::from_blast_edges(&self.edges);
    }
}

impl Eq for BlastRadius {}

/// Serde helper: omit `blastRadius` when None or empty.
pub fn blast_radius_skip(value: &Option<BlastRadius>) -> bool {
    match value {
        None => true,
        Some(br) => br.is_empty_for_serde(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::impact::enrichment::edge_confidence::ConfidenceClass;

    fn call(file: &str, hop: u32, edited: bool, class: ConfidenceClass) -> BlastEdge {
        BlastEdge {
            hop,
            direction: "caller".into(),
            from_symbol: "user".into(),
            from_file: file.into(),
            to_symbol: "used".into(),
            to_file: "src/seed.rs".into(),
            resolution_status: String::new(),
            evidence: String::new(),
            confidence: None,
            expandable: false,
            confidence_class: class,
            callee_id: None,
            from_line: None,
            to_edited: edited,
        }
    }

    #[test]
    fn read_order_puts_sure_users_of_a_changed_symbol_first() {
        use ConfidenceClass::{Ambiguous, Resolved};
        let edges = vec![
            call("src/a_far.rs", 2, false, Resolved),
            call("src/b_unsure.rs", 1, false, Ambiguous),
            call("src/c_sure.rs", 1, false, Resolved),
            call("src/d_changed_unsure.rs", 1, true, Ambiguous),
            call("src/e_changed.rs", 1, true, Resolved),
        ];
        let mut files: Vec<String> = edges.iter().map(|e| e.from_file.clone()).collect();
        files.push("src/0_no_edge.rs".into());
        files.push("tests/outside.rs".into());
        let used = OutsideUse {
            symbol: "used".into(),
            line: Some(7),
            more: 0,
        };
        let radius = BlastRadius {
            edges,
            must_touch_files: files,
            priority_files: ["src/d_changed_unsure.rs", "src/e_changed.rs"]
                .map(String::from)
                .into(),
            outside_uses: [("tests/outside.rs".to_string(), used)].into(),
            ..Default::default()
        };
        assert_eq!(
            radius.read_order(),
            [
                "src/e_changed.rs",
                "src/d_changed_unsure.rs",
                "src/c_sure.rs",
                "tests/outside.rs",
                "src/a_far.rs",
                "src/b_unsure.rs",
                "src/0_no_edge.rs",
            ]
        );
    }

    #[test]
    fn file_links_takes_the_strongest_link_and_counts_the_others() {
        use ConfidenceClass::{Ambiguous, Resolved};
        let mut other = call("src/a.rs", 1, false, Resolved);
        other.to_symbol = "another".into();
        let mut unsure = call("src/a.rs", 1, false, Ambiguous);
        unsure.to_symbol = "alpha".into();
        // The same call, listed again at a later hop by a cycle.
        let again = call("src/a.rs", 2, false, Resolved);
        let radius = BlastRadius {
            edges: vec![unsure, again, call("src/a.rs", 1, false, Resolved), other],
            ..Default::default()
        };
        let links = radius.file_links();
        let link = links["src/a.rs"];
        assert_eq!(link.edge.to_symbol, "another");
        assert_eq!(link.edge.hop, 1);
        assert_eq!(link.more, 2);
    }

    /// Pre-0117 blast edges omit confidenceClass; must still deserialize and hydrate.
    #[test]
    fn blast_edge_legacy_json_deserializes_and_hydrates() {
        let legacy = r#"{
            "hop": 1,
            "direction": "caller",
            "fromSymbol": "caller_fn",
            "fromFile": "src/a.rs",
            "toSymbol": "seed_fn",
            "toFile": "src/b.rs",
            "resolutionStatus": "RESOLVED",
            "evidence": "call_expr",
            "expandable": true
        }"#;
        let mut edge: BlastEdge =
            serde_json::from_str(legacy).expect("legacy edge without confidenceClass");
        assert_eq!(edge.confidence_class, ConfidenceClass::Unknown);
        edge.hydrate_confidence_class();
        assert_eq!(edge.confidence_class, ConfidenceClass::Resolved);

        let legacy_radius = r#"{
            "depthRequested": 1,
            "depthApplied": 1,
            "edges": [{
                "hop": 1,
                "direction": "caller",
                "fromSymbol": "caller_fn",
                "fromFile": "src/a.rs",
                "toSymbol": "seed_fn",
                "toFile": "src/b.rs",
                "resolutionStatus": "RESOLVED",
                "evidence": "scip:ref",
                "expandable": true
            }],
            "mustTouchFiles": [],
            "mustTouchSymbols": [],
            "testHints": [],
            "honestyNotes": []
        }"#;
        let mut radius: BlastRadius =
            serde_json::from_str(legacy_radius).expect("legacy radius without summary");
        assert_eq!(radius.confidence_summary.total, 0);
        radius.hydrate_confidence();
        assert_eq!(radius.edges[0].confidence_class, ConfidenceClass::ScipBound);
        assert_eq!(radius.confidence_summary.total, 1);
        assert_eq!(radius.confidence_summary.scip_bound, 1);
        assert_eq!(radius.confidence_summary.expandable, 1);
    }
}
