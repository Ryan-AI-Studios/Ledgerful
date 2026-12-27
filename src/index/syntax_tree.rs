//! Parsing of source text for every extractor.
//!
//! The extractors walk the tree by recursion, so a very deep tree overflows the
//! stack and ends the run. Such a tree is not handed out.

use std::cell::RefCell;
use tree_sitter::{Language, Node, Parser, Tree};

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

/// How many trees a thread keeps (0804). About ten extractors read each file one
/// after the other, some of them with a second text made from it.
const KEPT_TREES: usize = 2;

/// The longest text whose tree is kept. A tree takes many times the memory of
/// its text.
const MAX_KEPT_TEXT: usize = 1024 * 1024;

/// A text that was parsed, and what came of it.
struct Parsed {
    language: Language,
    text: Box<[u8]>,
    tree: Result<Tree, NoTree>,
}

thread_local! {
    /// The last used one is at the end.
    static KEPT: RefCell<Vec<Parsed>> = const { RefCell::new(Vec::new()) };
}

/// The tree of `text`, unless it is deeper than [`MAX_DEPTH`]. A thread that asks
/// again for the text it has just read gets the same tree.
pub(crate) fn parse(parser: &mut Parser, text: impl AsRef<[u8]>) -> Result<Tree, NoTree> {
    let text = text.as_ref();
    let Some(language) = parser.language().map(|language| (*language).clone()) else {
        return Err(NoTree::Unparsed);
    };
    if text.len() > MAX_KEPT_TEXT {
        return parse_anew(parser, text);
    }
    let kept = KEPT.with_borrow_mut(|kept| {
        let at = kept
            .iter()
            .position(|parsed| parsed.language == language && *parsed.text == *text)?;
        let parsed = kept.remove(at);
        let tree = parsed.tree.clone();
        kept.push(parsed);
        Some(tree)
    });
    if let Some(tree) = kept {
        return tree;
    }
    let tree = parse_anew(parser, text);
    KEPT.with_borrow_mut(|kept| {
        if kept.len() >= KEPT_TREES {
            kept.remove(0);
        }
        kept.push(Parsed {
            language,
            text: text.into(),
            tree: tree.clone(),
        });
    });
    tree
}

fn parse_anew(parser: &mut Parser, text: &[u8]) -> Result<Tree, NoTree> {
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
