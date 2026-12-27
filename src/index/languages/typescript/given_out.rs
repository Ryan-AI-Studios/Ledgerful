//! The names that a script only gives out: `export default { a }` or
//! `module.exports = { a }`. That is no use of a name, as `export { a }` is
//! none (0798).

use std::collections::HashSet;
use tree_sitter::Node;

/// Where each such name starts. Functions are not entered: a name inside one is
/// used by it. One walk from the root, as asking a node for its parent searches
/// from the root again.
pub(super) fn name_starts(root: Node, content: &str) -> HashSet<usize> {
    let mut starts = HashSet::new();
    let mut cursor = root.walk();
    // Each node with whether it is given out. Without recursion, for deep trees.
    let mut nodes = vec![(root, false)];
    while let Some((node, given)) = nodes.pop() {
        let kind = node.kind();
        if matches!(
            kind,
            "function_declaration"
                | "function_expression"
                | "generator_function"
                | "generator_function_declaration"
                | "arrow_function"
                | "method_definition"
        ) {
            continue;
        }
        if given && matches!(kind, "identifier" | "shorthand_property_identifier") {
            starts.insert(node.start_byte());
        }
        // `module.exports = ..` and `exports.a = ..`.
        let exported = (kind == "assignment_expression"
            && node
                .child_by_field_name("left")
                .and_then(|left| left.utf8_text(content.as_bytes()).ok())
                .is_some_and(|left| {
                    left == "module.exports"
                        || left.starts_with("module.exports.")
                        || left.starts_with("exports.")
                }))
        .then(|| node.child_by_field_name("right"))
        .flatten();
        for child in node.children(&mut cursor) {
            let child_given = match kind {
                "export_statement" => true,
                // `exports = module.exports = { a }`.
                "assignment_expression" => given || exported == Some(child),
                "object"
                | "pair"
                | "array"
                | "parenthesized_expression"
                | "as_expression"
                | "satisfies_expression" => given,
                _ => false,
            };
            nodes.push((child, child_given));
        }
    }
    starts
}
