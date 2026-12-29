use crate::config::model::Config;
use crate::impact::packet::ImpactPacket;
pub mod adr_provider;
pub mod affected_flows;
pub mod api;
pub mod blast;
pub mod change_hints;
pub mod ci_gates;
pub mod ci_predictor;
pub mod ci_self_awareness;
pub mod contracts;
pub mod coupling;
pub mod coverage;
pub mod data_models;
pub mod dead_code;
pub mod deploy;
pub mod edge_confidence;
pub mod environment;
pub mod federated;
pub mod gone_imports;
pub mod hotspots;
pub mod infrastructure;
pub mod kg_provider;
pub mod knowledge;
pub(crate) mod manifest_changes;
pub mod observability;
pub(crate) mod previous_version;
pub(crate) mod removed_callers;
pub mod runtime_usage;
pub mod services;
pub mod signature_delta;
pub(crate) mod surface_changes;
pub(crate) mod test_callers;
pub mod test_gaps;
pub(crate) mod ts_paths;
use crate::impact::budget::AnalysisBudget;
use crate::state::storage::StorageManager;
use miette::Result;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Context provided to every enrichment provider during the impact analysis lifecycle.
pub struct EnrichmentContext<'a> {
    pub storage: &'a StorageManager,
    pub config: &'a Config,
    pub file_id_map: HashMap<PathBuf, i64>,
    pub project_root: PathBuf,
    pub warnings: Arc<Mutex<Vec<String>>>,
    /// 0034: the impact run's global backstop deadline. Providers that spawn
    /// long-running work (notably `FederatedProvider`) thread this through to
    /// their subprocess/walk so a multi-sibling federated run shares one
    /// deadline instead of each walk getting a fresh budget.
    ///
    /// When `opts.overall_deadline` is set this Instant equals that overall
    /// emit deadline; when it is `None` this is `now + federation.scan_timeout()`
    /// (default 120s). **Never** pass this field to [`poll_overall_stop`](crate::impact::budget::poll_overall_stop)
    /// — that helper must see [`Self::overall_deadline`] or it will lie
    /// `scope=overall` on the 0034 backstop (0389 / OpenCode B1).
    pub deadline: Instant,
    /// Session (0308): skip HotspotProvider and CouplingProvider::enrich_temporal.
    pub skip_git_history_enrichment: bool,
    /// Resolved history-walk budget (0308). Distinct from the 0034 federation backstop.
    pub history_budget: Option<AnalysisBudget>,
    /// Prospective / explicit `--timeout` overall emit Instant (0389).
    /// `None` on working-tree without `--timeout`. Distinct from [`Self::deadline`].
    pub overall_deadline: Option<Instant>,
}

impl<'a> EnrichmentContext<'a> {
    pub fn add_warning(&self, warning: String) {
        if let Ok(mut warnings) = self.warnings.lock() {
            warnings.push(warning);
        }
    }
}

/// A modular component responsible for enriching an ImpactPacket with specific domain data.
pub trait EnrichmentProvider: Send + Sync {
    /// Returns the human-readable name of the provider (for logging/diagnostics).
    fn name(&self) -> &'static str;

    /// Executes the enrichment logic.
    fn enrich(&self, context: &EnrichmentContext, packet: &mut ImpactPacket) -> Result<()>;
}
