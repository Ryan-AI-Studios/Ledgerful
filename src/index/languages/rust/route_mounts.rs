//! Where the router of a `.route(..)` call is mounted, as far as its own file
//! says it (0881). A prefix that is not sure is none.

use super::routes::{call_arguments, function_has_test_attrs, literal_text, text_of};
use crate::index::syntax_tree::Surroundings;
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

/// Methods of a router that give the router back.
const ROUTER_METHODS: &[&str] = &[
    "route",
    "route_layer",
    "route_service",
    "layer",
    "nest",
    "nest_service",
    "merge",
    "with_state",
    "fallback",
    "fallback_service",
    "method_not_allowed_fallback",
    "without_v07_checks",
    "clone",
    "into",
    // Of a `Result` or an `Option` that holds a router.
    "unwrap",
    "expect",
    "context",
    "with_context",
];

/// Methods that use a router up: nothing can nest it afterwards.
const CONSUMERS: &[&str] = &[
    "oneshot",
    "call",
    "ready",
    "into_service",
    "as_service",
    "into_make_service",
    "into_make_service_with_connect_info",
];

/// What holds a router: a variable of a function, or what a function returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Owner<'c> {
    Variable {
        function: usize,
        /// The `let` that makes it: a later one of the name is another variable.
        /// The function for a parameter.
        binding: usize,
        name: &'c str,
    },
    Function(usize),
}

/// Where one value of a router goes.
enum End<'c> {
    Unknown,
    At {
        /// The `nest` calls on the way, joined.
        prefix: String,
        /// It passed through a call that may not give the router back.
        wrapped: bool,
        /// `None`: it is not nested any further.
        target: Option<Owner<'c>>,
    },
}

pub(super) struct Mounts<'t, 'a> {
    content: &'a str,
    around: &'a Surroundings<'t>,
    parents: HashMap<usize, Node<'t>>,
    /// The places that read a variable, by function and name.
    uses: HashMap<(usize, &'a str), Vec<Node<'t>>>,
    /// The same places by name alone, each with its function.
    readers: HashMap<&'a str, Vec<(usize, Node<'t>)>>,
    /// The `let` declarations of a name in a function, each with its block.
    lets: HashMap<(usize, &'a str), Vec<(Node<'t>, Node<'t>)>>,
    /// The calls of a bare name.
    calls: HashMap<&'a str, Vec<Node<'t>>>,
    /// The inline modules of the file.
    modules: HashSet<&'a str>,
    /// Calls through a path by the name of the function: the last part of the
    /// path, and the call.
    path_calls: HashMap<&'a str, Vec<(&'a str, Node<'t>)>>,
    /// The free functions, also by name.
    functions: HashMap<usize, Node<'t>>,
    names: HashMap<&'a str, Vec<Node<'t>>>,
    /// `None`: not sure. `Some("")`: not nested.
    done: HashMap<Owner<'a>, Option<String>>,
}

/// `outer` in front of `inner`; either can be empty.
fn join(outer: &str, inner: &str) -> String {
    if outer.is_empty() {
        return inner.to_string();
    }
    if inner.is_empty() {
        return outer.to_string();
    }
    format!(
        "{}/{}",
        outer.trim_end_matches('/'),
        inner.trim_start_matches('/')
    )
}

fn is_field(parent: Node, field: &str, node: Node) -> bool {
    parent
        .child_by_field_name(field)
        .is_some_and(|child| child.id() == node.id())
}

/// Whether the identifier `node` reads the variable of its name.
fn is_read(node: Node, parent: Node) -> bool {
    let kind = parent.kind();
    !(kind.ends_with("_pattern")
        || matches!(
            kind,
            "closure_parameters" | "scoped_identifier" | "use_list" | "use_as_clause"
        )
        || (matches!(kind, "let_declaration" | "parameter") && is_field(parent, "pattern", node))
        || (kind == "assignment_expression" && is_field(parent, "left", node))
        || (matches!(kind, "call_expression" | "generic_function")
            && is_field(parent, "function", node))
        || (matches!(kind, "function_item" | "mod_item") && is_field(parent, "name", node)))
}

impl<'t, 'a> Mounts<'t, 'a> {
    pub(super) fn new(root: Node<'t>, around: &'a Surroundings<'t>, content: &'a str) -> Self {
        let mut mounts = Self {
            content,
            around,
            parents: HashMap::new(),
            uses: HashMap::new(),
            readers: HashMap::new(),
            lets: HashMap::new(),
            calls: HashMap::new(),
            modules: HashSet::new(),
            path_calls: HashMap::new(),
            functions: HashMap::new(),
            names: HashMap::new(),
            done: HashMap::new(),
        };
        // Each node with the function around it, 0 for none.
        let mut stack = vec![(root, 0usize)];
        while let Some((node, function)) = stack.pop() {
            let inside = if node.kind() == "function_item" {
                node.id()
            } else {
                function
            };
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                mounts.parents.insert(child.id(), node);
                mounts.note(child, node, inside);
                stack.push((child, inside));
            }
        }
        mounts
    }

    fn note(&mut self, node: Node<'t>, parent: Node<'t>, function: usize) {
        let content = self.content;
        match node.kind() {
            "identifier" if is_read(node, parent) => {
                let name = text_of(node, content);
                self.uses.entry((function, name)).or_default().push(node);
                self.readers.entry(name).or_default().push((function, node));
            }
            "let_declaration" => {
                if let Some(name) = node
                    .child_by_field_name("pattern")
                    .filter(|name| name.kind() == "identifier")
                {
                    self.lets
                        .entry((function, text_of(name, content)))
                        .or_default()
                        .push((node, parent));
                }
            }
            "call_expression" => {
                let Some(mut callee) = node.child_by_field_name("function") else {
                    return;
                };
                if callee.kind() == "generic_function"
                    && let Some(inner) = callee.child_by_field_name("function")
                {
                    callee = inner;
                }
                if callee.kind() == "identifier" {
                    self.calls
                        .entry(text_of(callee, content))
                        .or_default()
                        .push(node);
                } else if callee.kind() == "scoped_identifier"
                    && let Some(path) = callee.child_by_field_name("path")
                    && let Some(name) = callee.child_by_field_name("name")
                {
                    let path = path.child_by_field_name("name").unwrap_or(path);
                    self.path_calls
                        .entry(text_of(name, content))
                        .or_default()
                        .push((text_of(path, content), node));
                }
            }
            "mod_item" => {
                if let Some(name) = node.child_by_field_name("name") {
                    self.modules.insert(text_of(name, content));
                }
            }
            "function_item" if self.holds_items(parent) => {
                if let Some(name) = node.child_by_field_name("name") {
                    self.functions.insert(node.id(), node);
                    self.names
                        .entry(text_of(name, content))
                        .or_default()
                        .push(node);
                }
            }
            _ => {}
        }
    }

    /// Whether `parent` is a file or an inline module: an `impl` block has a
    /// list of items too.
    fn holds_items(&self, parent: Node<'t>) -> bool {
        parent.kind() == "source_file"
            || (parent.kind() == "declaration_list"
                && self
                    .parents
                    .get(&parent.id())
                    .is_some_and(|above| above.kind() == "mod_item"))
    }

    /// Whether the uses of the free function `name` are not all plain calls: a
    /// call through a path such as `self::` or `api::`, with an inline module
    /// `api` of this file, or the function given away as a value.
    fn used_otherwise(&self, name: &'a str, of_tests: bool) -> bool {
        let counts = |node: Node<'t>| of_tests || !self.in_test_code(node);
        self.path_calls
            .get(name)
            .into_iter()
            .flatten()
            .any(|(path, call)| {
                (matches!(*path, "self" | "super" | "crate") || self.modules.contains(path))
                    && counts(*call)
            })
            || self
                .readers
                .get(name)
                .into_iter()
                .flatten()
                // A variable of that name is not the function.
                .any(|&(function, node)| {
                    self.binding(function, name, node) == function && counts(node)
                })
    }

    /// The inline module around `node`, 0 for none.
    fn module_of(&self, node: Node<'t>) -> usize {
        let mut current = node;
        while let Some(&parent) = self.parents.get(&current.id()) {
            if parent.kind() == "mod_item" {
                return parent.id();
            }
            current = parent;
        }
        0
    }

    /// The mount prefix of the routes that the `.route(..)` call `route`
    /// registers.
    pub(super) fn prefix(&mut self, route: Node<'t>) -> Option<String> {
        let end = self.follow(route, None)?;
        if let End::At {
            target: Some(owner),
            ..
        } = &end
        {
            self.resolve(*owner);
        }
        self.value(&end).filter(|prefix| !prefix.is_empty())
    }

    /// The prefix of one end, when its target is resolved.
    fn value(&self, end: &End<'a>) -> Option<String> {
        let End::At {
            prefix,
            wrapped,
            target,
        } = end
        else {
            return None;
        };
        let outer = match target {
            // Not in `done`: the owner holds itself.
            Some(owner) => self.done.get(owner).cloned().flatten()?,
            None => String::new(),
        };
        if *wrapped && !outer.is_empty() {
            return None;
        }
        Some(join(&outer, prefix))
    }

    /// Fill `done` for `start` and all it goes into. A stack, no recursion.
    fn resolve(&mut self, start: Owner<'a>) {
        let mut stack = vec![start];
        let mut open: HashMap<Owner<'a>, Vec<End<'a>>> = HashMap::new();
        while let Some(&owner) = stack.last() {
            if self.done.contains_key(&owner) {
                stack.pop();
            } else if let Some(ends) = open.get(&owner) {
                // All must agree. A router that goes nowhere is not nested.
                let mut values = ends.iter().map(|end| self.value(end));
                let value = match values.next() {
                    Some(first) => first.filter(|f| values.all(|v| v.as_ref() == Some(f))),
                    None => Some(String::new()),
                };
                self.done.insert(owner, value);
                stack.pop();
            } else {
                let ends = self.ends_of(owner);
                for end in &ends {
                    if let End::At {
                        target: Some(next), ..
                    } = end
                        && !self.done.contains_key(next)
                        && !open.contains_key(next)
                        && *next != owner
                    {
                        stack.push(*next);
                    }
                }
                open.insert(owner, ends);
            }
        }
    }

    /// Where the value of `owner` goes, each place that reads it.
    fn ends_of(&self, owner: Owner<'a>) -> Vec<End<'a>> {
        match owner {
            Owner::Variable {
                function,
                binding,
                name,
            } => self
                .uses
                .get(&(function, name))
                .into_iter()
                .flatten()
                .filter(|&&node| self.binding(function, name, node) == binding)
                .filter_map(|&node| self.follow(node, Some(owner)))
                .collect(),
            Owner::Function(id) => {
                let Some(function) = self.functions.get(&id) else {
                    return Vec::new();
                };
                let Some(name) = function.child_by_field_name("name") else {
                    return Vec::new();
                };
                let name = text_of(name, self.content);
                // A test that nests the router says nothing about the program.
                let of_tests = self.in_test_code(*function);
                let calls: Vec<Node<'t>> = self
                    .calls
                    .get(name)
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|call| of_tests || !self.in_test_code(*call))
                    .collect();
                // A bare name in another module can mean another function.
                let module = self.module_of(*function);
                let namesakes = || {
                    let all = self.names.get(name).into_iter().flatten();
                    all.filter(|node| of_tests || !self.in_test_code(**node))
                        .count()
                };
                if self.used_otherwise(name, of_tests)
                    || (!calls.is_empty() && namesakes() > 1)
                    || calls.iter().any(|call| self.module_of(*call) != module)
                {
                    return vec![End::Unknown];
                }
                calls
                    .into_iter()
                    .filter_map(|call| self.follow(call, Some(owner)))
                    .collect()
            }
        }
    }

    /// Whether `node` stands in a test function or a `#[cfg(test)]` module.
    fn in_test_code(&self, node: Node<'t>) -> bool {
        let mut current = Some(node);
        while let Some(node) = current {
            if node.kind() == "function_item"
                && function_has_test_attrs(node, self.around, self.content)
            {
                return true;
            }
            if node.kind() == "mod_item" {
                let mut previous = self.around.prev_sibling(node);
                while let Some(before) = previous {
                    match before.kind() {
                        "attribute_item" if text_of(before, self.content).contains("cfg(test)") => {
                            return true;
                        }
                        "attribute_item" | "line_comment" | "block_comment" => {}
                        _ => break,
                    }
                    previous = self.around.prev_sibling(before);
                }
            }
            current = self.parents.get(&node.id()).copied();
        }
        false
    }

    /// The `let` that the variable `name` at `node` is of: the last one before
    /// it in a block around it. The function when there is none.
    fn binding(&self, function: usize, name: &'a str, node: Node<'t>) -> usize {
        let at = node.start_byte();
        self.lets
            .get(&(function, name))
            .into_iter()
            .flatten()
            .filter(|(made, block)| made.end_byte() <= at && at < block.end_byte())
            .max_by_key(|(made, _)| made.end_byte())
            .map_or(function, |(made, _)| made.id())
    }

    /// The variable that the `let` or assignment `node` gives a value.
    fn variable(&self, node: Node<'t>, name: Node<'t>) -> Option<Owner<'a>> {
        if name.kind() != "identifier" {
            return None;
        }
        let mut function = 0;
        let mut current = node;
        while let Some(&parent) = self.parents.get(&current.id()) {
            if parent.kind() == "function_item" {
                function = parent.id();
                break;
            }
            current = parent;
        }
        let text = text_of(name, self.content);
        let binding = if node.kind() == "let_declaration" {
            node.id()
        } else {
            self.binding(function, text, name)
        };
        Some(Owner::Variable {
            function,
            binding,
            name: text,
        })
    }

    /// What the function around the returned value `node` gives back.
    fn returned(&self, node: Node<'t>) -> Option<Option<Owner<'a>>> {
        let mut current = node;
        while let Some(&parent) = self.parents.get(&current.id()) {
            match parent.kind() {
                "closure_expression" | "async_block" => return None,
                "function_item" => {
                    let free = self.functions.contains_key(&parent.id());
                    return Some(free.then(|| Owner::Function(parent.id())));
                }
                _ => current = parent,
            }
        }
        None
    }

    /// Follow the router value `start` up to what holds it. `None`: it goes
    /// back into `from`, which says nothing.
    fn follow(&self, start: Node<'t>, from: Option<Owner<'a>>) -> Option<End<'a>> {
        let mut node = start;
        let mut prefix = String::new();
        let mut wrapped = false;
        while let Some(&parent) = self.parents.get(&node.id()) {
            match parent.kind() {
                "field_expression" if is_field(parent, "value", node) => {
                    let Some(name) = parent.child_by_field_name("field") else {
                        return Some(End::Unknown);
                    };
                    let name = text_of(name, self.content);
                    let mut callee = parent;
                    let mut call = self.parents.get(&callee.id()).copied();
                    if let Some(generic) = call.filter(|c| c.kind() == "generic_function") {
                        callee = generic;
                        call = self.parents.get(&callee.id()).copied();
                    }
                    let Some(call) = call.filter(|c| is_field(*c, "function", callee)) else {
                        return Some(End::Unknown);
                    };
                    if CONSUMERS.contains(&name) {
                        break;
                    }
                    wrapped |= !ROUTER_METHODS.contains(&name);
                    node = call;
                }
                "arguments" => {
                    let Some(&call) = self.parents.get(&parent.id()) else {
                        return Some(End::Unknown);
                    };
                    let Some(callee) = call.child_by_field_name("function") else {
                        return Some(End::Unknown);
                    };
                    let method = callee.kind() == "field_expression";
                    let name = callee
                        .child_by_field_name("field")
                        .or_else(|| callee.child_by_field_name("name"))
                        .unwrap_or(callee);
                    match text_of(name, self.content) {
                        "nest" if method && !wrapped => {
                            let arguments = call_arguments(call);
                            let [path, router] = arguments[..] else {
                                return Some(End::Unknown);
                            };
                            let Some(path) = literal_text(path, self.content)
                                .filter(|_| router.id() == node.id())
                            else {
                                return Some(End::Unknown);
                            };
                            prefix = join(&path, &prefix);
                        }
                        // The place of the router is not known.
                        "nest" | "nest_service" => return Some(End::Unknown),
                        "merge" if method => {}
                        "Ok" | "Some" if callee.kind() == "identifier" => {}
                        "serve" => break,
                        _ => wrapped = true,
                    }
                    node = call;
                }
                "let_declaration" if is_field(parent, "value", node) => {
                    let owner = parent
                        .child_by_field_name("pattern")
                        .and_then(|name| self.variable(parent, name));
                    return self.held_by(owner, from, prefix, wrapped);
                }
                "assignment_expression" if is_field(parent, "right", node) => {
                    let owner = parent
                        .child_by_field_name("left")
                        .and_then(|name| self.variable(parent, name));
                    return self.held_by(owner, from, prefix, wrapped);
                }
                "await_expression"
                | "try_expression"
                | "parenthesized_expression"
                | "else_clause"
                | "match_block"
                | "unsafe_block" => node = parent,
                "if_expression" if !is_field(parent, "condition", node) => node = parent,
                "match_arm" if is_field(parent, "value", node) => node = parent,
                "match_expression" if is_field(parent, "body", node) => node = parent,
                "expression_statement" => {
                    // An `if` or `match` at the end of a block is wrapped in a
                    // statement without `;`. Any other value is dropped here.
                    let block_like = matches!(
                        node.kind(),
                        "if_expression" | "match_expression" | "unsafe_block" | "block"
                    );
                    if !block_like || text_of(parent, self.content).ends_with(';') {
                        break;
                    }
                    node = parent;
                }
                "block" => {
                    let mut cursor = parent.walk();
                    let last = parent
                        .named_children(&mut cursor)
                        .filter(|n| !matches!(n.kind(), "line_comment" | "block_comment"))
                        .last();
                    if last.map(|n| n.id()) != Some(node.id()) {
                        break;
                    }
                    match self.parents.get(&parent.id()) {
                        Some(above) if above.kind() == "function_item" => {
                            return match self.returned(parent) {
                                Some(target) => self.end_at(target, from, prefix, wrapped),
                                None => Some(End::Unknown),
                            };
                        }
                        _ => node = parent,
                    }
                }
                "return_expression" => {
                    return match self.returned(parent) {
                        Some(target) => self.end_at(target, from, prefix, wrapped),
                        None => Some(End::Unknown),
                    };
                }
                "source_file" | "declaration_list" => break,
                _ => return Some(End::Unknown),
            }
        }
        self.end_at(None, from, prefix, wrapped)
    }

    fn held_by(
        &self,
        owner: Option<Owner<'a>>,
        from: Option<Owner<'a>>,
        prefix: String,
        wrapped: bool,
    ) -> Option<End<'a>> {
        match owner {
            Some(owner) => self.end_at(Some(owner), from, prefix, wrapped),
            None => Some(End::Unknown),
        }
    }

    fn end_at(
        &self,
        target: Option<Owner<'a>>,
        from: Option<Owner<'a>>,
        prefix: String,
        wrapped: bool,
    ) -> Option<End<'a>> {
        // `app = app.route(..)`, but not a router that nests itself.
        if target.is_some() && target == from && prefix.is_empty() {
            return None;
        }
        Some(End::At {
            prefix,
            wrapped,
            target,
        })
    }
}
