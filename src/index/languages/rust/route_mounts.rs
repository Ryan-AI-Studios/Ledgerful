//! Where the router of a `.route(..)` call is mounted, as far as its own file
//! says it (0881), and the routers of other files that the file mounts (0896).
//! A prefix that is not sure is none.

use super::routes::{call_arguments, function_has_test_attrs, literal_text, text_of};
use super::symbols::cfg_attr_is_exact_test;
use crate::index::routes::LinkedMount;
use crate::index::syntax_tree::Surroundings;
use std::collections::hash_map::Entry;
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

/// Methods of a router whose arguments are no routers.
const NO_ROUTER_ARGUMENTS: &[&str] = &[
    "route",
    "route_layer",
    "route_service",
    "layer",
    "with_state",
    "fallback",
    "method_not_allowed_fallback",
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
struct End<'c> {
    /// It went into a `nest` or `merge`, or a function that returns a `Router`.
    routed: bool,
    /// It was handed to something that takes no router.
    handed: bool,
    /// `None`: not known.
    at: Option<At<'c>>,
}

struct At<'c> {
    /// The `nest` calls on the way, joined.
    prefix: String,
    /// It passed through a call that may not give the router back.
    wrapped: bool,
    target: Target<'c>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target<'c> {
    /// It is not nested any further.
    Program,
    /// A method returns it: its callers are not followed.
    Method,
    Owner(Owner<'c>),
}

/// What a walk has seen so far.
#[derive(Default)]
struct Seen {
    routed: bool,
    handed: bool,
}

/// The outermost holder of a router.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Top {
    /// It is served or dropped where it is.
    Program,
    /// A free function at the top of the file that nothing in the file calls,
    /// so another file can.
    Function(usize),
    Unsure,
}

#[derive(Clone)]
struct Place {
    prefix: String,
    top: Top,
}

#[derive(Clone)]
struct Told {
    /// `None`: the prefix is not sure.
    place: Option<Place>,
    routed: bool,
}

impl Told {
    /// All ends must agree.
    fn and(self, other: Told) -> Told {
        let place = match (self.place, other.place) {
            (Some(first), Some(second)) if first.prefix == second.prefix => Some(Place {
                top: if first.top == second.top {
                    first.top
                } else {
                    Top::Unsure
                },
                prefix: first.prefix,
            }),
            _ => None,
        };
        Told {
            place,
            routed: self.routed || other.routed,
        }
    }
}

/// Whether the return type of `function` names `Router`.
fn returns_router(function: Node, content: &str) -> bool {
    function
        .child_by_field_name("return_type")
        .is_some_and(|returned| {
            text_of(returned, content)
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .any(|word| word == "Router")
        })
}

/// The parts of a path as written; a leading `::` gives an empty first part.
fn segments<'a>(node: Node, content: &'a str) -> Vec<&'a str> {
    text_of(node, content).split("::").map(str::trim).collect()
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
    /// The modules that the file declares.
    modules: HashSet<&'a str>,
    /// Those with a body or a `#[path]`: their file is not told by the layout.
    inline_modules: HashSet<&'a str>,
    /// Those at the top of the file whose file the layout tells.
    file_modules: HashSet<&'a str>,
    /// The paths that `use` declarations bind, by block or module and name.
    /// `None`: two different ones.
    imports: HashMap<(usize, &'a str), Option<Vec<&'a str>>>,
    /// Calls through a path by the name of the function: the last part of the
    /// path, and the call.
    path_calls: HashMap<&'a str, Vec<(&'a str, Node<'t>)>>,
    /// The free functions, also by name.
    functions: HashMap<usize, Node<'t>>,
    names: HashMap<&'a str, Vec<Node<'t>>>,
    done: HashMap<Owner<'a>, Told>,
}

/// `outer` in front of `inner`; either can be empty. A router that is nested at
/// `/`, as axum 0.7 allows, is where the outer one is.
pub(crate) fn join(outer: &str, inner: &str) -> String {
    if outer.is_empty() {
        return inner.to_string();
    }
    if inner.is_empty() || inner == "/" {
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
            inline_modules: HashSet::new(),
            file_modules: HashSet::new(),
            imports: HashMap::new(),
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
                    let name = text_of(name, content);
                    self.modules.insert(name);
                    if node.child_by_field_name("body").is_some() || self.has_path(node) {
                        self.inline_modules.insert(name);
                    } else if parent.kind() == "source_file" {
                        self.file_modules.insert(name);
                    }
                }
            }
            "use_declaration" => {
                if let Some(argument) = node.child_by_field_name("argument") {
                    self.note_use(parent.id(), argument);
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

    /// Whether a `#[path]` attribute stands above the module `node`.
    fn has_path(&self, node: Node<'t>) -> bool {
        let mut previous = self.around.prev_sibling(node);
        while let Some(before) = previous {
            match before.kind() {
                "attribute_item" => {
                    let text = text_of(before, self.content).replace(' ', "");
                    if text.starts_with("#[path=") {
                        return true;
                    }
                }
                "line_comment" | "block_comment" => {}
                _ => break,
            }
            previous = self.around.prev_sibling(before);
        }
        false
    }

    /// The names that the `use` tree `argument` binds in `scope`.
    fn note_use(&mut self, scope: usize, argument: Node<'t>) {
        let content = self.content;
        let mut stack = vec![(argument, Vec::<&'a str>::new())];
        while let Some((node, mut path)) = stack.pop() {
            match node.kind() {
                "use_list" => {
                    let mut cursor = node.walk();
                    for child in node.named_children(&mut cursor) {
                        stack.push((child, path.clone()));
                    }
                }
                "scoped_use_list" => {
                    if let Some(front) = node.child_by_field_name("path") {
                        path.extend(segments(front, content));
                    }
                    if let Some(list) = node.child_by_field_name("list") {
                        stack.push((list, path));
                    }
                }
                "use_as_clause" => {
                    if let Some(original) = node.child_by_field_name("path")
                        && let Some(alias) = node.child_by_field_name("alias")
                    {
                        path.extend(segments(original, content));
                        self.bind(scope, Some(text_of(alias, content)), path);
                    }
                }
                "use_wildcard" | "line_comment" | "block_comment" => {}
                _ => {
                    path.extend(segments(node, content));
                    self.bind(scope, None, path);
                }
            }
        }
    }

    fn bind(&mut self, scope: usize, alias: Option<&'a str>, mut path: Vec<&'a str>) {
        if path.len() > 1 && path.last() == Some(&"self") {
            path.pop();
        }
        let Some(name) = alias.or_else(|| path.last().copied()) else {
            return;
        };
        match self.imports.entry((scope, name)) {
            Entry::Vacant(free) => {
                free.insert(Some(path));
            }
            Entry::Occupied(mut taken) => {
                if taken.get().as_ref() != Some(&path) {
                    taken.insert(None);
                }
            }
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
    /// registers, and the name of the function under which their router leaves
    /// the file, if it does.
    pub(super) fn place(&mut self, route: Node<'t>) -> (Option<String>, Option<&'a str>) {
        let Some(end) = self.follow(route, None) else {
            return (None, None);
        };
        let Some(place) = self.settle(&end).place else {
            return (None, None);
        };
        let router = match place.top {
            Top::Function(id) => self.name_of(id),
            _ => None,
        };
        let prefix = Some(place.prefix).filter(|prefix| !prefix.is_empty());
        (prefix, router)
    }

    /// The routers of other files that this file mounts, in the order of the
    /// calls.
    pub(super) fn linked(&mut self) -> Vec<LinkedMount> {
        let by_path = self.path_calls.values().flatten().map(|(_, call)| *call);
        let mut calls: Vec<Node<'t>> = self.calls.values().flatten().copied().collect();
        calls.extend(by_path);
        calls.sort_by_key(|call| call.start_byte());

        let mut mounts = Vec::new();
        for call in calls {
            if self.in_test_code(call) {
                continue;
            }
            let Some((module, name)) = self.elsewhere(call) else {
                continue;
            };
            let Some(end) = self.follow(call, None) else {
                continue;
            };
            let told = self.settle(&end);
            if !told.routed {
                continue;
            }
            let (parent, prefix) = match told.place {
                Some(Place {
                    prefix,
                    top: Top::Program,
                }) => (None, Some(prefix)),
                Some(Place {
                    prefix,
                    top: Top::Function(id),
                }) => match self.name_of(id) {
                    Some(parent) => (Some(parent.to_string()), Some(prefix)),
                    None => (None, None),
                },
                _ => (None, None),
            };
            mounts.push(LinkedMount {
                parent,
                module,
                name,
                prefix,
                replaces: false,
            });
        }
        mounts
    }

    /// The module path and name of the function that `call` calls, when it is
    /// one of another file of this crate: a path from `crate`, `self` or
    /// `super`, with `use` and `as` applied.
    fn elsewhere(&self, call: Node<'t>) -> Option<(String, String)> {
        let mut callee = call.child_by_field_name("function")?;
        if callee.kind() == "generic_function" {
            callee = callee.child_by_field_name("function")?;
        }
        if !matches!(callee.kind(), "identifier" | "scoped_identifier") {
            return None;
        }
        let mut path = segments(callee, self.content);
        let bare = callee.kind() == "identifier";

        // The blocks around the call, up to its module.
        let mut scopes = Vec::new();
        let mut current = call;
        let mut inline = false;
        while let Some(&parent) = self.parents.get(&current.id()) {
            if matches!(parent.kind(), "block" | "declaration_list" | "source_file") {
                scopes.push(parent.id());
                if self.holds_items(parent) {
                    inline = parent.kind() != "source_file";
                    break;
                }
            }
            if bare
                && parent.kind() == "function_item"
                && self.lets.contains_key(&(parent.id(), path[0]))
            {
                return None;
            }
            current = parent;
        }

        // An import can name another import.
        for step in 0..8 {
            let first = *path.first()?;
            if matches!(first, "crate" | "self" | "super") {
                break;
            }
            let import = scopes
                .iter()
                .find_map(|scope| self.imports.get(&(*scope, first)));
            match import {
                Some(None) => return None,
                Some(Some(full)) if full.first() != Some(&first) => {
                    path.splice(0..1, full.iter().copied());
                }
                // A bare name that no `use` brings in is of this file.
                _ if bare && step == 0 && import.is_none() => return None,
                _ if !inline && self.file_modules.contains(first) => {
                    path.insert(0, "self");
                }
                _ => return None,
            }
        }

        let first = *path.first()?;
        let second = path.get(1).copied()?;
        let known = match first {
            "crate" => !self.inline_modules.contains(second),
            // `self::name` is a function of this file.
            "self" => !inline && path.len() > 2 && self.file_modules.contains(second),
            "super" => !inline,
            _ => false,
        };
        let is_name =
            |part: &&str| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_');
        if !known || !path.iter().all(is_name) {
            return None;
        }
        let (name, module) = path.split_last()?;
        Some((module.join("::"), name.to_string()))
    }

    fn name_of(&self, function: usize) -> Option<&'a str> {
        let name = self.functions.get(&function)?.child_by_field_name("name")?;
        Some(text_of(name, self.content))
    }

    /// Resolve what `end` goes into, and say what it tells.
    fn settle(&mut self, end: &End<'a>) -> Told {
        if let Some(At {
            target: Target::Owner(owner),
            ..
        }) = &end.at
        {
            self.resolve(*owner);
        }
        self.told(end)
    }

    /// What one end tells, when its target is resolved.
    fn told(&self, end: &End<'a>) -> Told {
        let mut routed = end.routed;
        if !end.handed
            && let Some(At {
                target: Target::Owner(owner),
                ..
            }) = &end.at
        {
            routed |= self.done.get(owner).is_some_and(|told| told.routed);
        }
        let place = end.at.as_ref().and_then(|at| {
            let (outer, top) = match at.target {
                Target::Program => (String::new(), Top::Program),
                Target::Method => (String::new(), Top::Unsure),
                // Not in `done`: the owner holds itself.
                Target::Owner(owner) => {
                    let place = self.done.get(&owner)?.place.as_ref()?;
                    (place.prefix.clone(), place.top)
                }
            };
            if at.wrapped && !outer.is_empty() {
                return None;
            }
            // What the call gives back may not be the router, so another file
            // cannot be told to mount it.
            let top = if at.wrapped && top != Top::Program {
                Top::Unsure
            } else {
                top
            };
            Some(Place {
                prefix: join(&outer, &at.prefix),
                top,
            })
        });
        Told { place, routed }
    }

    /// The top of a holder that nothing reads.
    fn top_of_unread(&self, owner: Owner<'a>) -> Top {
        let Owner::Function(id) = owner else {
            return Top::Program;
        };
        let Some(function) = self.functions.get(&id) else {
            return Top::Unsure;
        };
        let at_top = self
            .parents
            .get(&id)
            .is_some_and(|above| above.kind() == "source_file");
        let uncalled = self.name_of(id).is_some_and(|name| {
            self.calls
                .get(name)
                .into_iter()
                .flatten()
                .all(|call| self.in_test_code(*call))
        });
        if at_top && uncalled && !self.in_test_code(*function) {
            Top::Function(id)
        } else {
            Top::Unsure
        }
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
                let value = ends
                    .iter()
                    .map(|end| self.told(end))
                    .reduce(Told::and)
                    .unwrap_or_else(|| Told {
                        place: Some(Place {
                            prefix: String::new(),
                            top: self.top_of_unread(owner),
                        }),
                        routed: false,
                    });
                self.done.insert(owner, value);
                stack.pop();
            } else {
                let ends = self.ends_of(owner);
                for end in &ends {
                    if let Some(At {
                        target: Target::Owner(next),
                        ..
                    }) = &end.at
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
                    return vec![End {
                        routed: false,
                        handed: false,
                        at: None,
                    }];
                }
                calls
                    .into_iter()
                    .filter_map(|call| self.follow(call, Some(owner)))
                    .collect()
            }
        }
    }

    /// Whether `node`, a file or the body of an item, begins with `#![cfg(test)]`.
    fn is_test_body(&self, node: Node<'t>) -> bool {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "inner_attribute_item" => {
                    let attribute = text_of(child, self.content).replacen("#!", "#", 1);
                    if cfg_attr_is_exact_test(&attribute) {
                        return true;
                    }
                }
                "line_comment" | "block_comment" => {}
                _ => return false,
            }
        }
        false
    }

    /// Whether `node` stands in a test function or in anything, such as a module,
    /// an `impl` or a `let`, that has a `#[cfg(test)]`.
    fn in_test_code(&self, node: Node<'t>) -> bool {
        let mut current = Some(node);
        while let Some(node) = current {
            if node.kind() == "function_item"
                && function_has_test_attrs(node, self.around, self.content)
            {
                return true;
            }
            if self.is_test_body(node) {
                return true;
            }
            let mut previous = self.around.prev_sibling(node);
            while let Some(before) = previous {
                match before.kind() {
                    "attribute_item" if cfg_attr_is_exact_test(text_of(before, self.content)) => {
                        return true;
                    }
                    "attribute_item" | "line_comment" | "block_comment" => {}
                    _ => break,
                }
                previous = self.around.prev_sibling(before);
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
    fn returned(&self, node: Node<'t>, seen: &mut Seen) -> Option<Target<'a>> {
        let mut current = node;
        while let Some(&parent) = self.parents.get(&current.id()) {
            match parent.kind() {
                "closure_expression" | "async_block" => return None,
                "function_item" => {
                    seen.routed |= returns_router(parent, self.content);
                    let free = self.functions.contains_key(&parent.id());
                    return Some(if free {
                        Target::Owner(Owner::Function(parent.id()))
                    } else {
                        Target::Method
                    });
                }
                _ => current = parent,
            }
        }
        None
    }

    /// Follow the router value `start` up to what holds it. `None`: it goes
    /// back into `from`, which says nothing.
    fn follow(&self, start: Node<'t>, from: Option<Owner<'a>>) -> Option<End<'a>> {
        let mut seen = Seen::default();
        let at = self.climb(start, from, &mut seen)?;
        Some(End {
            routed: seen.routed && !seen.handed,
            handed: seen.handed,
            at,
        })
    }

    /// The walk of [`Self::follow`]. `Some(None)`: the place is not known.
    fn climb(
        &self,
        start: Node<'t>,
        from: Option<Owner<'a>>,
        seen: &mut Seen,
    ) -> Option<Option<At<'a>>> {
        let mut node = start;
        let mut prefix = String::new();
        let mut wrapped = false;
        while let Some(&parent) = self.parents.get(&node.id()) {
            match parent.kind() {
                "field_expression" if is_field(parent, "value", node) => {
                    let Some(name) = parent.child_by_field_name("field") else {
                        return Some(None);
                    };
                    let name = text_of(name, self.content);
                    let mut callee = parent;
                    let mut call = self.parents.get(&callee.id()).copied();
                    if let Some(generic) = call.filter(|c| c.kind() == "generic_function") {
                        callee = generic;
                        call = self.parents.get(&callee.id()).copied();
                    }
                    let Some(call) = call.filter(|c| is_field(*c, "function", callee)) else {
                        return Some(None);
                    };
                    if CONSUMERS.contains(&name) {
                        break;
                    }
                    wrapped |= !ROUTER_METHODS.contains(&name);
                    node = call;
                }
                "arguments" => {
                    let Some(&call) = self.parents.get(&parent.id()) else {
                        return Some(None);
                    };
                    let Some(callee) = call.child_by_field_name("function") else {
                        return Some(None);
                    };
                    let method = callee.kind() == "field_expression";
                    let name = callee
                        .child_by_field_name("field")
                        .or_else(|| callee.child_by_field_name("name"))
                        .unwrap_or(callee);
                    let name = text_of(name, self.content);
                    let first = parent.named_child(0).map(|first| first.id());
                    let is_path = name.starts_with("nest") && first == Some(node.id());
                    seen.routed |=
                        method && matches!(name, "nest" | "nest_service" | "merge") && !is_path;
                    seen.handed |= method && NO_ROUTER_ARGUMENTS.contains(&name);
                    match name {
                        "nest" if method && !wrapped => {
                            let arguments = call_arguments(call);
                            let [path, router] = arguments[..] else {
                                return Some(None);
                            };
                            let Some(path) = literal_text(path, self.content)
                                .filter(|_| router.id() == node.id())
                            else {
                                return Some(None);
                            };
                            prefix = join(&path, &prefix);
                        }
                        // The place of the router is not known.
                        "nest" | "nest_service" => return Some(None),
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
                            return match self.returned(parent, seen) {
                                Some(target) => {
                                    self.end_at(target, from, prefix, wrapped).map(Some)
                                }
                                None => Some(None),
                            };
                        }
                        _ => node = parent,
                    }
                }
                "return_expression" => {
                    return match self.returned(parent, seen) {
                        Some(target) => self.end_at(target, from, prefix, wrapped).map(Some),
                        None => Some(None),
                    };
                }
                "source_file" | "declaration_list" => break,
                _ => return Some(None),
            }
        }
        self.end_at(Target::Program, from, prefix, wrapped)
            .map(Some)
    }

    fn held_by(
        &self,
        owner: Option<Owner<'a>>,
        from: Option<Owner<'a>>,
        prefix: String,
        wrapped: bool,
    ) -> Option<Option<At<'a>>> {
        match owner {
            Some(owner) => self
                .end_at(Target::Owner(owner), from, prefix, wrapped)
                .map(Some),
            None => Some(None),
        }
    }

    fn end_at(
        &self,
        target: Target<'a>,
        from: Option<Owner<'a>>,
        prefix: String,
        wrapped: bool,
    ) -> Option<At<'a>> {
        // `app = app.route(..)`, but not a router that nests itself.
        if let Target::Owner(owner) = target
            && from == Some(owner)
            && prefix.is_empty()
        {
            return None;
        }
        Some(At {
            prefix,
            wrapped,
            target,
        })
    }
}
