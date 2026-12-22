mod builder;
mod persist;
mod state;
mod types;

pub use builder::CallGraphBuilder;
#[cfg(test)]
#[cfg(test)]
pub(crate) use builder::before_write_lock;
pub(crate) use builder::parse_symbol_kind;
pub(crate) use builder::{CallerLookupRow, lookup_caller_id};
pub use state::{CallGraphState, call_graph_state};
pub(crate) use state::{
    build_ms, claim_post_commit_rebuild, generation as call_graph_generation,
    invalidate as invalidate_call_graph, set_build_ms,
};
pub use types::{CallEdge, CallGraph, CallGraphStats, CallKind, ResolutionStatus};

#[cfg(test)]
mod tests;
