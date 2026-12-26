mod builder;
mod persist;
mod state;
mod types;

pub use builder::CallGraphBuilder;
pub(crate) use builder::{CallerLookupRow, lookup_caller_id, modules_around, resolve_edge};
#[cfg(test)]
pub(crate) use builder::{before_write_lock, parse_symbol_kind};
#[cfg(test)]
pub(crate) use state::set_built;
pub use state::{CallGraphState, RESOLVE_RULES, call_graph_state};
pub(crate) use state::{
    build_ms, claim_post_commit_rebuild, generation as call_graph_generation,
    invalidate as invalidate_call_graph, set_build_ms,
};
pub use types::{CallEdge, CallGraph, CallGraphStats, CallKind, ResolutionStatus};

#[cfg(test)]
mod tests;
