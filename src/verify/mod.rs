/// The remedy wording for "use your own checks". A macro, so that `concat!` can
/// splice it into every constant that names it. `verify.mode` is part of it,
/// because `ledgerful init` writes `mode = "auto"`, which rejects steps.
macro_rules! own_checks_remedy {
    () => {
        "set verify.mode = \"explicit\" and [[verify.steps]] in config"
    };
}

pub mod assurance;
pub mod auto_policy;
pub mod ci_predictor;
pub mod engine;
pub mod explanation;
pub mod fail_block;
pub mod ipc_verify;
pub(crate) mod no_checks;
pub mod plan;
pub mod predict;
pub mod predictor;
pub mod probability;
pub mod results;
pub mod run_coverage;
pub mod runner;
pub(crate) mod runner_evidence;
pub mod selection_evidence;
pub mod semantic_predictor;
pub mod signatures;
pub mod suggestions;
pub(crate) mod summary;
pub mod timeouts;
