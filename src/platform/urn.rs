use crate::state::graph_kinds::NodeKind;

pub fn build_urn(kind: NodeKind, identifier: &str) -> String {
    // Normalize identifier: replace backslashes with forward slashes for cross-platform stability
    let normalized = identifier.replace('\\', "/");
    format!("urn:ledgerful:{}:{}", kind, normalized)
}

pub const SYMBOL_URN_PREFIX: &str = "urn:ledgerful:symbol:";
pub const TEST_URN_PREFIX: &str = "urn:ledgerful:test:";

/// The id of a symbol or test node. The file is part of it, so that two
/// symbols with one name in different files stay two nodes.
pub fn symbol_urn(kind: NodeKind, file_path: &str, qualified_name: &str) -> String {
    build_urn(kind, &format!("{file_path}::{qualified_name}"))
}
