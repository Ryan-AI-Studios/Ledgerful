mod builder;
mod file_uses;
mod persist;
mod receivers;
mod sight;
mod state;
mod types;

pub use builder::CallGraphBuilder;
pub(crate) use builder::{
    CallerIndex, CallerLookupRow, around_call, keeps_row, lookup_caller_id, needs_module,
    resolve_edge,
};
#[cfg(test)]
pub(crate) use builder::{before_write_lock, parse_symbol_kind};
pub(crate) use file_uses::{FileUseCollector, INSERT_FILE_USE};
pub(crate) use receivers::{Receivers, object_type_of, python_type, script_type_of};
pub(crate) use sight::Sight;
#[cfg(test)]
pub(crate) use state::set_built;
pub use state::{CallGraphState, RESOLVE_RULES, call_graph_state};
pub(crate) use state::{
    build_ms, claim_post_commit_rebuild, generation as call_graph_generation,
    invalidate as invalidate_call_graph, post_commit_claim, set_build_ms,
};
pub(crate) use types::{
    ABOVE_EVIDENCE, EXPRESSION_EVIDENCE, GO_EVIDENCE, GO_RECEIVER_EVIDENCE, INIT_BASE_EVIDENCE,
    INIT_EVIDENCE, ITSELF_EVIDENCE, InitMark, JAVA_EVIDENCE, LOADED_CALL, MADE_EVIDENCE,
    NEW_EVIDENCE, ORDER_EVIDENCE, OWN_EVIDENCE, SUPER_EVIDENCE, THIS_EVIDENCE, ThisMark,
    VALUE_EVIDENCE, go_marks, init_mark, made_mark, stored_evidence, this_mark,
};
pub use types::{CallEdge, CallGraph, CallGraphStats, CallKind, ResolutionStatus};

#[cfg(test)]
mod tests;
