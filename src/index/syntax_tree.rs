//! Parsing of source text for every extractor.
//!
//! The extractors walk the tree by recursion, so a very deep tree overflows the
//! stack and ends the run. Such a tree is not handed out.

use tree_sitter::{Node, Parser, Tree};

/// The deepest tree that is read. Hand-written code stays below about 200
/// levels, but each `else if` or chained call adds two and each term of a long
/// sum adds one, and generated files have thousands of them.
///
/// Chosen with [`STACK_BYTES`]: `f(f(..` with 2,000 brackets overflowed 4 MiB
/// in a release build, about 1 KiB a level. A debug build needs a few times
/// that.
pub(crate) const MAX_DEPTH: usize = 10_000;

/// The stack of every thread that runs the extractors. Only address space is
/// reserved.
pub const STACK_BYTES: usize = if cfg!(debug_assertions) {
    160 * 1024 * 1024
} else {
    64 * 1024 * 1024
};

/// Why there is no tree for a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error, miette::Diagnostic)]
pub(crate) enum NoTree {
    #[error("the parser gave no tree")]
    Unparsed,
    #[error(
        "the code is nested too deeply to be read (more than {} levels)",
        MAX_DEPTH
    )]
    TooDeep,
}

/// Whether `error` says that the code is nested too deeply. Another run gives
/// the same, so it is no reason to keep older rows or to try again.
pub(crate) fn is_too_deep(error: &miette::Report) -> bool {
    error.downcast_ref::<NoTree>() == Some(&NoTree::TooDeep)
}

/// The tree of `text`, unless it is deeper than [`MAX_DEPTH`].
pub(crate) fn parse(parser: &mut Parser, text: impl AsRef<[u8]>) -> Result<Tree, NoTree> {
    let tree = parser.parse(text, None).ok_or(NoTree::Unparsed)?;
    if is_deeper_than(&tree, MAX_DEPTH) {
        return Err(NoTree::TooDeep);
    }
    Ok(tree)
}

/// The nodes above `node` in the tree of `root`, the root first.
///
/// `Node::parent` searches from the root on each call, so a loop up the tree
/// costs depth squared. A walk carries these nodes along; this gives them to a
/// reader that was handed a node without them, such as a query match.
pub(crate) fn nodes_above<'t>(root: Node<'t>, node: Node<'t>) -> Vec<Node<'t>> {
    let mut above = Vec::new();
    let mut current = root;
    while current.id() != node.id() {
        let Some(child) = current.child_with_descendant(node) else {
            break;
        };
        above.push(current);
        current = child;
    }
    above
}

/// Without recursion; stops at the first node below `limit`. The root is at 0.
fn is_deeper_than(tree: &Tree, limit: usize) -> bool {
    // `TreeCursor::depth` counts again on each call.
    let mut depth = 0;
    let mut cursor = tree.walk();
    loop {
        if cursor.goto_first_child() {
            depth += 1;
            if depth > limit {
                return true;
            }
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return false;
            }
            depth -= 1;
        }
    }
}

/// Run `body` on a thread with [`STACK_BYTES`], for a caller whose own stack is
/// not ours to size.
pub(crate) fn on_deep_stack<T: Send>(body: impl FnOnce() -> T + Send) -> std::io::Result<T> {
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, body)?;
        Ok(thread
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
    })
}

#[cfg(test)]
#[path = "syntax_tree_tests.rs"]
mod tests;
