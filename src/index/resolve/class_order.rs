//! The order in which Python asks a class and the classes above it, C3 (0906).
//!
//! `module_calls` says which class each base is. A class from outside the
//! project has classes above it that are not read. They are all from outside,
//! but they can say which of two classes Python asks first: after `V(mixin, A)`
//! with an unread `mixin`, whether `A` or a class of the project comes next is
//! not known. So each order is followed only as far as the classes of the
//! project and their written bases say it.

use std::collections::{HashMap, HashSet};

/// So many classes of the project are in one order at most, the one asked about
/// among them.
const MAX_CLASSES: usize = 30;

/// A class in an order.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Node {
    /// A class of the project, by its file and name: also when two imports
    /// call it by different names.
    Class(i64, String),
    /// A class from outside the project, by the module and name it is taken
    /// from. Two that may be one stay two: the lookup then ends earlier.
    Outside(String),
}

/// What is known of the order of a class.
#[derive(Debug, Clone)]
pub(super) struct Line {
    /// The start of the order, the class first. Its last can be a class from
    /// outside, never one before it.
    pub(super) next: Vec<Node>,
    /// What follows `next` is not known.
    pub(super) open: bool,
    /// The classes of the project in the whole order, in `next` or not.
    pub(super) all: HashSet<Node>,
}

impl Line {
    /// Whether `node` surely stands below the head of this order.
    fn holds_back(&self, node: &Node) -> bool {
        self.next.iter().skip(1).any(|below| below == node)
            || (self.open && self.all.contains(node) && self.next.first() != Some(node))
    }
}

/// The order of `start`. `bases` gives those of a class of the project as
/// written, `None` when one of them is not sure. No order then, and none for a
/// cycle, for an order that Python refuses and for more than [`MAX_CLASSES`]
/// classes.
pub(super) fn order_of(
    start: Node,
    bases: &mut impl FnMut(i64, &str) -> Option<Vec<Node>>,
) -> Option<Line> {
    linearize(start, bases, &mut Vec::new(), &mut HashMap::new())
}

/// `below` are the classes on the way to `node`, `done` the orders that are
/// already known, so that a diamond is read once.
fn linearize(
    node: Node,
    bases: &mut impl FnMut(i64, &str) -> Option<Vec<Node>>,
    below: &mut Vec<Node>,
    done: &mut HashMap<Node, Line>,
) -> Option<Line> {
    if let Some(line) = done.get(&node) {
        return Some(line.clone());
    }
    let line = match &node {
        Node::Outside(_) => Line {
            next: vec![node.clone()],
            open: true,
            all: HashSet::new(),
        },
        Node::Class(file_id, name) => {
            if below.contains(&node) || below.len() >= MAX_CLASSES {
                return None;
            }
            let above = bases(*file_id, name)?;
            below.push(node.clone());
            let mut all = HashSet::from([node.clone()]);
            let mut lines = Vec::with_capacity(above.len() + 1);
            for base in &above {
                let line = linearize(base.clone(), bases, below, done)?;
                all.extend(line.all.iter().cloned());
                lines.push(line);
            }
            below.pop();
            // The written order of the bases counts too.
            lines.push(Line {
                next: above,
                open: false,
                all: HashSet::new(),
            });
            let (merged, open) = merge(lines)?;
            let mut next = vec![node.clone()];
            next.extend(merged);
            Line { next, open, all }
        }
    };
    if line.all.len() > MAX_CLASSES {
        return None;
    }
    done.insert(node, line.clone());
    Some(line)
}

/// The merge of C3, as far as it is sure: the first head of a line that is
/// below the head of no line, until all lines are empty. Returns what was
/// taken, and whether more follows that is not known. `None` when Python
/// refuses the order.
fn merge(mut lines: Vec<Line>) -> Option<(Vec<Node>, bool)> {
    let mut order = Vec::new();
    loop {
        let mut taken = None;
        for line in &lines {
            let Some(head) = line.next.first() else {
                if line.open {
                    // Its head is not known, and it comes before the others.
                    return Some((order, true));
                }
                continue;
            };
            let known = |other: &Line| !other.next.is_empty() && other.holds_back(head);
            if lines.iter().any(known) {
                continue;
            }
            // A later line whose head is not known can have it below that.
            let unknown = |other: &Line| other.next.is_empty() && other.all.contains(head);
            if lines.iter().any(|other| other.open && unknown(other)) {
                return Some((order, true));
            }
            taken = Some(head.clone());
            break;
        }
        let Some(head) = taken else {
            let empty = lines.iter().all(|line| line.next.is_empty());
            return empty.then_some((order, false));
        };
        if matches!(head, Node::Outside(_)) {
            // Surely the next one only when no other class from outside can
            // have it above itself.
            let sure = lines.iter().filter(|line| line.open).all(|line| {
                let mut outside = line.next.iter();
                outside.find(|node| matches!(node, Node::Outside(_))) == Some(&head)
            });
            if sure {
                order.push(head);
            }
            return Some((order, true));
        }
        for line in &mut lines {
            if line.next.first() == Some(&head) {
                line.next.remove(0);
            }
        }
        order.push(head);
    }
}

#[cfg(test)]
mod tests {
    use super::{Node, order_of};

    fn class(name: &str) -> Node {
        Node::Class(1, name.to_string())
    }

    /// The names in the order of `start`, by `hierarchy` of name and bases, with
    /// `?` when what follows is not known. A base in lower case is from outside;
    /// a class that is not listed is unsure.
    fn order(hierarchy: &[(&str, &str)], start: &str) -> Option<String> {
        let mut bases = |_: i64, name: &str| {
            let (_, above) = hierarchy.iter().find(|(class, _)| *class == name)?;
            let node = |base: &str| match base.chars().all(char::is_lowercase) {
                true => Node::Outside(base.to_string()),
                false => class(base),
            };
            Some(above.split_whitespace().map(node).collect())
        };
        let line = order_of(class(start), &mut bases)?;
        let mut names: Vec<String> = line
            .next
            .into_iter()
            .map(|node| match node {
                Node::Class(_, name) | Node::Outside(name) => name,
            })
            .collect();
        if line.open {
            names.push("?".to_string());
        }
        Some(names.join(" "))
    }

    fn check(hierarchy: &[(&str, &str)], start: &str, expected: &str) {
        let found = order(hierarchy, start);
        assert_eq!(found.as_deref(), Some(expected), "{hierarchy:?}");
    }

    #[test]
    fn the_order_is_that_of_c3() {
        let diamond = [("A", ""), ("B", "A"), ("C", "A"), ("D", "B C")];
        check(&diamond, "D", "D B C A");
        let deep = [
            ("O", ""),
            ("A", "O"),
            ("B", "O"),
            ("C", "O"),
            ("D", "O"),
            ("E", "O"),
            ("K1", "A B C"),
            ("K2", "D B E"),
            ("K3", "D A"),
            ("Z", "K1 K2 K3"),
        ];
        check(&deep, "Z", "Z K1 K2 K3 D A B C E O");
    }

    #[test]
    fn a_class_from_outside_ends_what_is_sure() {
        let mixins = [("M", ""), ("N", "")];
        let with = |bases| [mixins[0], mixins[1], ("V", bases)];
        check(&with("M N view"), "V", "V M N view ?");
        check(&with("M view N"), "V", "V M view ?");
        check(&with("login M"), "V", "V login ?");
        // Which of the two comes first, their own classes above could say.
        check(&with("login M view"), "V", "V ?");
        let shared = [("B", "base"), ("C", "base"), ("D", "B C")];
        check(&shared, "D", "D B C base ?");
        // `base` can have the method, and `C` may come after it.
        let one = [("B", "base"), ("C", ""), ("D", "B C")];
        check(&one, "D", "D B base ?");
        // `o3` can be a subclass of `o2`: Python then asks it before `P3`.
        let hidden = [
            ("P0", "o2 o0"),
            ("P1", "P0 o3"),
            ("P2", ""),
            ("P3", "P2 o2"),
            ("P4", "P1 P3"),
        ];
        check(&hidden, "P4", "P4 P1 P0 ?");
    }

    #[test]
    fn no_order_when_python_refuses_or_a_class_is_unsure() {
        for (hierarchy, start) in [
            (vec![("A", ""), ("B", "A"), ("X", "A B")], "X"),
            (vec![("A", ""), ("X", "A A")], "X"),
            (vec![("A", "B"), ("B", "A")], "A"),
            (vec![("A", "A")], "A"),
            (vec![("X", "A Gone"), ("A", "")], "X"),
        ] {
            assert_eq!(order(&hierarchy, start), None, "{hierarchy:?}");
        }
    }

    #[test]
    fn at_most_thirty_classes() {
        let chain = |length: usize| {
            let mut bases = |_: i64, name: &str| {
                let at: usize = name.parse().ok()?;
                let next = (at + 1 < length).then(|| class(&(at + 1).to_string()));
                Some(next.into_iter().collect())
            };
            order_of(class("0"), &mut bases).map(|line| line.next.len())
        };
        assert_eq!(chain(30), Some(30));
        assert_eq!(chain(31), None);
        assert_eq!(chain(1000), None);
    }
}
