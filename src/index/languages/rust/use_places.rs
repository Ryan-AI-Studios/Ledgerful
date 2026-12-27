//! Which module of a file holds each `use` and declares each function (0800).
//!
//! A test module can take a helper from another inline module of its file. The
//! import rows do not say where a `use` stands, so a file where that decides a
//! call gets more rows of `file_bindings`. Their names start with `#`, which no
//! call does, and several lines of one name are kept in one row.

use crate::index::bindings::FileBinding;
use crate::index::call_facts::{DECLARED_IN, INLINE_MODULES, RUST_PLACE, USED_IN};
use crate::index::references::expand_rust_use_arg;
use miette::{IntoDiagnostic, Result};
use std::collections::{BTreeSet, HashMap, HashSet};
use tree_sitter::{Node, Parser};

/// Where an item stands: the inline modules around it, `a::tests`, and the
/// function whose body holds it, or an empty text.
#[derive(Debug, Clone, Default)]
struct Place {
    modules: String,
    function: String,
}

/// The path of a macro call that can bring in names: `include!("gen.rs")`, and
/// `cfg_if! { .. }` around a `use` or a `mod`. It is no path that a `use` has,
/// so it leads nowhere, and the call is left to the lookup by name.
const FROM_MACRO: &str = "!";

/// A `use`, one for each name it binds.
struct Used {
    place: usize,
    public: bool,
    bound: String,
    path: String,
}

#[derive(Default)]
struct Read {
    places: Vec<Place>,
    modules: BTreeSet<String>,
    /// Function name, place and whether another module can see it.
    declared: Vec<(String, usize, bool)>,
    used: Vec<Used>,
}

impl Read {
    /// Whether the rows can decide a call: a `use` names an inline module of
    /// the file, two globs stand together, or two inline modules have a function
    /// of one name, so that only a `use` says which one the file passes on (0806).
    fn decides(&self) -> bool {
        if self.modules.is_empty() {
            return false;
        }
        let names: HashSet<&str> = self
            .modules
            .iter()
            .filter_map(|module| module.rsplit("::").next())
            .collect();
        let mut functions: HashMap<&str, &str> = HashMap::new();
        let twins = self.declared.iter().any(|(name, place, _)| {
            let place = &self.places[*place];
            place.function.is_empty()
                && !place.modules.is_empty()
                && *functions.entry(name).or_insert(&place.modules) != place.modules
        });
        if twins {
            return true;
        }
        let mut globs = HashSet::new();
        self.used.iter().any(|used| {
            // The last segment is the name that is taken, or `*`.
            let mut around = used.path.rsplit("::").skip(1);
            around.any(|segment| names.contains(segment))
                || (used.bound == "*"
                    && used.path != FROM_MACRO
                    && !globs.insert((
                        &self.places[used.place].modules,
                        &self.places[used.place].function,
                    )))
        })
    }

    /// The names that several `use` take from different paths.
    fn taken_twice(&self) -> HashSet<String> {
        let mut paths: HashMap<&str, &str> = HashMap::new();
        let mut names = HashSet::new();
        for used in self.used.iter().filter(|used| used.bound != "*") {
            let path = used.path.trim_end_matches("::self");
            if *paths.entry(&used.bound).or_insert(path) != path {
                names.insert(used.bound.clone());
            }
        }
        names
    }

    /// Whether a glob stands in an inline module or a function, so that it is
    /// not for the whole file (0806). `super::*` brings in nothing new.
    fn has_inner_glob(&self) -> bool {
        self.used.iter().any(|used| {
            let place = &self.places[used.place];
            used.bound == "*"
                && !matches!(used.path.as_str(), FROM_MACRO | "super::*")
                && !(place.modules.is_empty() && place.function.is_empty())
        })
    }
}

/// Add the rows of `content` to `bindings`. A file where they decide nothing
/// else can still have the rows of its globs and of the names it takes twice.
pub(crate) fn add(content: &str, bindings: &mut Vec<FileBinding>) -> Result<()> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .into_diagnostic()?;
    let tree = crate::index::syntax_tree::parse(&mut parser, content)?;
    let mut read = read(tree.root_node(), content);
    let mut rows: HashMap<String, BTreeSet<String>> = HashMap::new();
    if read.decides() {
        rows.entry(INLINE_MODULES.to_string())
            .or_default()
            .extend(read.modules.iter().cloned());
    } else if read.has_inner_glob() {
        read.declared.clear();
        let named = read.taken_twice();
        read.used
            .retain(|used| used.bound == "*" || named.contains(&used.bound));
    } else {
        return Ok(());
    }
    let seen_outside = |public: bool| if public { "pub" } else { "" };
    for (name, place, public) in &read.declared {
        let (place, public) = (&read.places[*place], seen_outside(*public));
        rows.entry(format!("{DECLARED_IN}{name}"))
            .or_default()
            .insert(format!("{}\t{}\t{public}", place.modules, place.function));
    }
    for used in &read.used {
        let place = &read.places[used.place];
        let public = seen_outside(used.public);
        rows.entry(format!("{USED_IN}{}", used.bound))
            .or_default()
            .insert(format!(
                "{}\t{}\t{public}\t{}",
                place.modules, place.function, used.path
            ));
    }
    bindings.extend(rows.into_iter().map(|(bound_name, lines)| FileBinding {
        bound_name,
        source_path: lines.into_iter().collect::<Vec<_>>().join("\n"),
        binding_kind: RUST_PLACE.to_string(),
        is_enumerable: false,
        is_local: false,
    }));
    Ok(())
}

/// Whether the macro call `node` can bring in names: it is `include!`, or holds
/// one, a `use` or a `mod`. A word of a text or a comment does not count.
fn brings_in(node: Node<'_>, content: &str) -> bool {
    let mut cursor = node.walk();
    let mut nodes = vec![node];
    while let Some(node) = nodes.pop() {
        if matches!(node.kind(), "use" | "mod") {
            return true;
        }
        let first = nodes.len();
        nodes.extend(node.children(&mut cursor));
        let includes = nodes[first..].windows(2).any(|pair| {
            let name = pair[0].utf8_text(content.as_bytes()).unwrap_or("");
            pair[1].kind() == "!"
                && matches!(pair[0].kind(), "identifier" | "scoped_identifier")
                && name.rsplit("::").next().map(str::trim) == Some("include")
        });
        if includes {
            return true;
        }
    }
    false
}

fn read(root: Node<'_>, content: &str) -> Read {
    let mut read = Read {
        places: vec![Place::default()],
        ..Read::default()
    };
    let text = |node: Node<'_>| node.utf8_text(content.as_bytes()).unwrap_or("").to_string();
    let mut cursor = root.walk();
    // `pub`, `pub(crate)` and the like; `pub(self)` is private.
    let public = |node: Node<'_>| {
        let mut walk = node.walk();
        node.children(&mut walk).any(|child| {
            child.kind() == "visibility_modifier"
                && text(child).split_whitespace().collect::<String>() != "pub(self)"
        })
    };
    // Without recursion. With each node, its place and whether it is an item of
    // an `impl` or a `trait`.
    let mut nodes = vec![(root, 0usize, false)];
    while let Some((node, mut place, mut in_type)) = nodes.pop() {
        match node.kind() {
            "mod_item" if node.child_by_field_name("body").is_some() => {
                if let Some(name) = node.child_by_field_name("name") {
                    let mut modules = read.places[place].modules.clone();
                    if !modules.is_empty() {
                        modules.push_str("::");
                    }
                    modules.push_str(&text(name));
                    read.modules.insert(modules.clone());
                    read.places.push(Place {
                        modules,
                        function: String::new(),
                    });
                    place = read.places.len() - 1;
                    in_type = false;
                }
            }
            "function_item" | "function_signature_item" => {
                if let Some(name) = node.child_by_field_name("name") {
                    let name = text(name);
                    if !in_type {
                        read.declared.push((name.clone(), place, public(node)));
                    }
                    let modules = read.places[place].modules.clone();
                    read.places.push(Place {
                        modules,
                        function: name,
                    });
                    place = read.places.len() - 1;
                    in_type = false;
                }
            }
            "impl_item" | "trait_item" => in_type = true,
            "macro_invocation" => {
                if brings_in(node, content) {
                    read.used.push(Used {
                        place,
                        public: true,
                        bound: "*".to_string(),
                        path: FROM_MACRO.to_string(),
                    });
                }
                continue;
            }
            "use_declaration" => {
                if let Some(argument) = node.child_by_field_name("argument") {
                    let public = public(node);
                    let mut found = Vec::new();
                    expand_rust_use_arg(argument, content, "", &mut found);
                    read.used.extend(found.into_iter().map(|binding| Used {
                        place,
                        public,
                        bound: binding.bound_name,
                        // A line of a row holds one path.
                        path: binding.source_path.split_whitespace().collect(),
                    }));
                }
                continue;
            }
            _ => {}
        }
        nodes.extend(
            node.children(&mut cursor)
                .map(|child| (child, place, in_type)),
        );
    }
    read
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `name=lines` of every row, with `,` for a tab and `;` for a line.
    fn rows(content: &str) -> Vec<String> {
        let mut bindings = Vec::new();
        add(content, &mut bindings).unwrap();
        let mut rows: Vec<String> = bindings
            .into_iter()
            .map(|row| {
                let lines = row.source_path.replace('\t', ",").replace('\n', ";");
                format!("{}={lines}", row.bound_name)
            })
            .collect();
        rows.sort();
        rows
    }

    #[test]
    fn a_use_and_a_function_say_where_they_stand() {
        let content = "pub fn help() {}\n\
            mod util { pub fn help() {} }\n\
            struct S;\nimpl S { fn help(&self) {} }\n\
            mod tests {\n\
                pub(crate) use super::util::{self, help as h};\n\
                fn a() { use super::*; fn help() {} }\n\
            }\n";
        assert_eq!(
            rows(content),
            [
                "#fn:a=tests,,",
                "#fn:help=,,pub;tests,a,;util,,pub",
                "#mods=tests;util",
                "#use:*=tests,a,,super::*",
                "#use:h=tests,,pub,super::util::help",
                "#use:util=tests,,pub,super::util::self",
            ]
        );
    }

    #[test]
    fn a_macro_that_can_bring_in_names_has_a_row() {
        let content = "mod util {}\nuse util::a;\ninclude!(\"gen.rs\");\n\
            mod tests { cfg_if! { if #[cfg(unix)] { use x::*; } } }\n\
            thread_local! { static A: u8 = 0; }\n";
        assert_eq!(
            rows(content),
            [
                "#mods=tests;util",
                "#use:*=,,pub,!;tests,,pub,!",
                "#use:a=,,,util::a",
            ]
        );
    }

    #[test]
    fn a_word_of_a_text_brings_in_nothing() {
        let macros = |calls: &str| {
            let content = format!("mod util {{}}\nuse util::a;\n{calls}\n");
            rows(&content).iter().any(|row| row.starts_with("#use:*="))
        };
        for calls in [
            "fn f() { assert!(true, \"must use a mod\"); }",
            "fn f() { println!(/* use */ \"{}\", used); }",
            "cfg_if! { if #[cfg(unix)] { fn f() {} } }",
            "fn f() { assert!(include > 0); assert_eq!(c.include, 1); }",
            "fn f() { assert!(include != 0 && !include); }",
        ] {
            assert!(!macros(calls), "{calls}");
        }
        for calls in [
            "std::include!(\"gen.rs\");",
            "include ! (\"gen.rs\");",
            "cfg_if! { if #[cfg(unix)] { include!(\"unix.rs\"); } }",
            "cfg_if! { if #[cfg(unix)] { mod unix; } }",
            "cfg_if! { if #[cfg(unix)] { core::include!(\"unix.rs\"); } }",
        ] {
            assert!(macros(calls), "{calls}");
        }
    }

    #[test]
    fn a_glob_of_a_module_or_a_function_has_a_row() {
        let content = "use a::*;\nfn f() { use b::*; }\nmod tests { use c::*; use d::e; }\n";
        assert_eq!(rows(content), ["#use:*=,,,a::*;,f,,b::*;tests,,,c::*"]);
        let content = "use a::x;\nuse a::y;\nmod tests { use c::*; use d::x; use a::y; }\n";
        assert_eq!(
            rows(content),
            ["#use:*=tests,,,c::*", "#use:x=,,,a::x;tests,,,d::x"]
        );
    }

    #[test]
    fn only_a_file_where_it_decides_gets_rows() {
        for content in [
            "include!(\"a.rs\");\ninclude!(\"b.rs\");\nmod tests { use super::*; }",
            "use a::*;\nuse b::*;\nfn f() {}",
            "fn f() {}\nmod tests { use super::*; }",
            "mod util {}\nuse crate::far::util;",
            "mod a { fn f() {} fn g() { fn h() {} } }\nmod b { fn h() {} }\nfn f() {}",
        ] {
            assert!(rows(content).is_empty(), "{content}");
        }
        for content in [
            "mod util {}\nmod tests { use super::util::*; }",
            "mod util {}\nmod tests { use super::util::help; }",
            "mod tests { use super::*; use crate::far::*; }",
            "mod a { fn f() {} }\nmod b { fn f() {} }\npub use crate::far::f;",
        ] {
            assert!(!rows(content).is_empty(), "{content}");
        }
    }
}
