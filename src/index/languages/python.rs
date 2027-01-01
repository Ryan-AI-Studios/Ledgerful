mod calls;
mod common;
mod decorators;
mod models;
mod observability;
mod routes;
mod self_calls;
mod symbols;
pub use calls::extract_calls;
pub(crate) use calls::{
    as_names, capture_names, imported_names, parameter_names, read_self_classes, self_classes,
    target_names,
};
pub(crate) use decorators::KEPT_BY_DECORATOR;
pub use models::extract_data_models;
pub use observability::{
    extract_error_handling, extract_logging_patterns, extract_telemetry_patterns,
};
pub use routes::{extract_file_routes, extract_routes};
pub(crate) use self_calls::SelfClasses;
pub use symbols::extract_symbols;

// Tests are co-located in their respective sub-modules.
