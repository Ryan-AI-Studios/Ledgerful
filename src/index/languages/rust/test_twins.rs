//! A test may have the name of the function it tests (0783), and so may two
//! functions in two inline modules (0806). The index keeps one row per name and
//! kind of a file, so they need two names.

use super::symbols::cfg_attr_is_exact_test;
use crate::index::resolve::META_CALL_MODULE;
use crate::index::symbols::{META_IN_TESTS, Symbol, SymbolKind};
use crate::index::syntax_tree::Surroundings;
use std::collections::{BTreeMap, HashMap, HashSet};
use tree_sitter::Node;

/// Where an item stands.
#[derive(Debug, Default)]
pub(super) struct Place {
    /// The inline modules around it, `a::tests`.
    modules: String,
    /// It exists only in test builds.
    test: bool,
    /// One of the modules has a `#[cfg(..)]` that is not about tests.
    variant: bool,
    /// A function or method that is not inside another function.
    callable: bool,
}

impl Place {
    /// `is_test` says that the item itself is a `#[test]`.
    pub(super) fn of(
        node: Node<'_>,
        above: &[Node<'_>],
        around: &Surroundings<'_>,
        content: &str,
        is_test: bool,
    ) -> Self {
        let mut modules = Vec::new();
        let mut test = is_test || is_test_only(node, around, content);
        let mut variant = false;
        let mut nested = false;
        for &item in above.iter().rev() {
            if item.kind() == "mod_item"
                && let Some(name) = item.child_by_field_name("name")
            {
                modules.extend(name.utf8_text(content.as_bytes()));
                variant |= super::call_facts::attributes(item, around, content)
                    .into_iter()
                    .any(|text| text.starts_with("#[cfg(") && !cfg_attr_is_exact_test(text));
            }
            nested |= item.kind() == "function_item";
            test |= matches!(item.kind(), "mod_item" | "impl_item" | "function_item")
                && is_test_only(item, around, content);
        }
        modules.reverse();
        Self {
            modules: modules.join("::"),
            test,
            variant,
            callable: !nested && matches!(node.kind(), "function_item" | "function_signature_item"),
        }
    }

    /// Tell [`Symbol::is_in_tests`] and the lookup of paths about it.
    pub(super) fn mark(&self, metadata: &mut BTreeMap<String, String>) {
        if self.test {
            metadata.insert(META_IN_TESTS.to_string(), "true".to_string());
        }
        if self.callable && !self.modules.is_empty() {
            metadata.insert(META_CALL_MODULE.to_string(), self.modules.clone());
        }
    }
}

fn is_test_only(node: Node<'_>, around: &Surroundings<'_>, content: &str) -> bool {
    super::call_facts::attributes(node, around, content)
        .into_iter()
        .any(cfg_attr_is_exact_test)
}

/// Keep the row of an item apart from its namesake in the tests of the file.
/// `places[i]` belongs to `symbols[i]`.
///
/// The test's item gets the qualified name `tests::render`. Where that is not
/// possible (a method, or a `#[cfg(test)]` twin beside it), the two share a row,
/// and the last of them decides it: that is never the one for tests. A namesake
/// inside a function has its own name already (0796), and still counts as one.
pub(super) fn separate(symbols: &mut [Symbol], places: &mut [Place]) {
    let nested: HashSet<(String, String)> = symbols
        .iter()
        .zip(places.iter())
        .filter(|(symbol, place)| {
            let name = symbol.qualified_name.as_deref();
            !place.test && name.is_some_and(|name| name.contains("::"))
        })
        .map(|(symbol, _)| (symbol.name.clone(), format!("{:?}", symbol.kind)))
        .collect();
    let mut rows: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (i, symbol) in symbols.iter().enumerate() {
        let name = symbol.qualified_name.as_ref().unwrap_or(&symbol.name);
        rows.entry((name.clone(), format!("{:?}", symbol.kind)))
            .or_default()
            .push(i);
    }
    for (row, twins) in rows {
        // Modules with an item of that name outside the tests.
        let taken: Vec<&str> = twins
            .iter()
            .filter(|i| !places[**i].test)
            .map(|i| places[*i].modules.as_str())
            .collect();
        let Some(own) = twins.iter().copied().rfind(|i| !places[*i].test) else {
            if nested.contains(&row) {
                for i in twins {
                    let (symbol, modules) = (&mut symbols[i], &places[i].modules);
                    if symbol.qualified_name.is_none() && !modules.is_empty() {
                        symbol.qualified_name = Some(format!("{modules}::{}", symbol.name));
                    }
                }
            }
            continue;
        };
        let mut last = own;
        for i in twins.into_iter().filter(|i| places[*i].test) {
            let symbol = &mut symbols[i];
            let modules = &places[i].modules;
            if symbol.qualified_name.is_none()
                && symbol.kind != SymbolKind::Module
                && !modules.is_empty()
                && !taken.contains(&modules.as_str())
            {
                symbol.qualified_name = Some(format!("{modules}::{}", symbol.name));
            } else {
                last = last.max(i);
            }
        }
        symbols.swap(own, last);
        places.swap(own, last);
    }
}

/// Keep functions of one name in different inline modules of a file apart.
/// Runs after [`separate`].
///
/// The one outside any module keeps its bare name, else the one of the first
/// module; the others get theirs, `imp::open`. Modules with a `#[cfg(..)]` hold
/// one function for several builds, which has one row, as two `cfg` twins have.
pub(super) fn separate_modules(symbols: &mut [Symbol], places: &mut [Place]) {
    let mut rows: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut taken: HashSet<String> = HashSet::new();
    for (i, symbol) in symbols.iter().enumerate() {
        if symbol.kind != SymbolKind::Function {
            continue;
        }
        match &symbol.qualified_name {
            Some(name) => {
                taken.insert(name.clone());
            }
            None => rows.entry(symbol.name.clone()).or_default().push(i),
        }
    }
    for (name, twins) in rows {
        // By module, in the order of the file.
        let mut groups: Vec<(Option<&str>, Vec<usize>)> = Vec::new();
        let mut group_of: HashMap<Option<&str>, usize> = HashMap::new();
        for i in twins {
            let module = (!places[i].variant).then_some(places[i].modules.as_str());
            let group = *group_of.entry(module).or_insert(groups.len());
            if group == groups.len() {
                groups.push((module, Vec::new()));
            }
            groups[group].1.push(i);
        }
        if groups.len() < 2 {
            continue;
        }
        let only_tests = |group: &[usize]| group.iter().all(|i| places[*i].test);
        let bare = groups
            .iter()
            .enumerate()
            .min_by_key(|(i, (module, group))| (only_tests(group), *module != Some(""), *i))
            .map_or(0, |(i, _)| i);
        let groups: Vec<Vec<usize>> = groups.into_iter().map(|(_, group)| group).collect();
        let mut stay = Vec::new();
        for (i, group) in groups.into_iter().enumerate() {
            let own = (i != bare)
                .then(|| end_with_the_code(symbols, places, &group))
                .flatten()
                .map(|last| &places[last].modules)
                .filter(|modules| !modules.is_empty())
                .map(|modules| format!("{modules}::{name}"));
            match own {
                Some(own) if taken.insert(own.clone()) => {
                    for i in group {
                        symbols[i].qualified_name = Some(own.clone());
                    }
                }
                _ => stay.extend(group),
            }
        }
        stay.sort_unstable();
        end_with_the_code(symbols, places, &stay);
    }
}

/// The last symbol of a name decides its row. Make it one that is not for
/// tests, if `group` has any, and give its place.
fn end_with_the_code(
    symbols: &mut [Symbol],
    places: &mut [Place],
    group: &[usize],
) -> Option<usize> {
    let last = *group.last()?;
    if let Some(own) = group.iter().copied().rfind(|i| !places[*i].test) {
        symbols.swap(own, last);
        places.swap(own, last);
    }
    Some(last)
}

#[cfg(test)]
mod tests {
    use crate::index::languages::rust::symbols::extract_symbols;

    /// `qualified name @ line` of every row, as the index stores them: the last of
    /// one name and kind wins.
    fn rows(content: &str) -> Vec<String> {
        let mut rows = std::collections::BTreeMap::new();
        for symbol in extract_symbols(content).unwrap().unwrap() {
            let name = symbol.qualified_name.unwrap_or(symbol.name);
            rows.insert(
                (name, format!("{:?}", symbol.kind)),
                symbol.line_start.unwrap(),
            );
        }
        rows.into_iter()
            .filter(|((_, kind), _)| kind != "Module")
            .map(|((name, _), line)| format!("{name} @ {line}"))
            .collect()
    }

    #[test]
    fn an_item_of_the_tests_never_takes_the_row_of_its_namesake() {
        for (content, expected) in [
            (
                "fn f() {}\n#[cfg(test)]\nmod tests {\n#[test]\nfn f() {}\n}",
                vec!["f @ 1", "tests::f @ 5"],
            ),
            (
                "#[cfg(test)]\nmod tests {\nfn f() {}\n}\nfn f() {}",
                vec!["f @ 5", "tests::f @ 3"],
            ),
            (
                "fn f() {}\nmod a {\n#[cfg(test)]\nmod tests {\nfn f() {}\n}\n}",
                vec!["a::tests::f @ 5", "f @ 1"],
            ),
            // Without `#[cfg(test)]`, only a `#[test]` is known to be one.
            (
                "fn f() {}\nmod tests {\n#[test]\nfn f() {}\n}",
                vec!["f @ 1", "tests::f @ 4"],
            ),
            (
                "struct S;\n#[cfg(test)]\nmod tests {\nstruct S;\n}",
                vec!["S @ 1", "tests::S @ 4"],
            ),
            // One module: `#[cfg(test)]` beside `#[cfg(not(test))]`.
            (
                "#[cfg(not(test))]\nfn f() {}\n#[cfg(test)]\nfn f() {}",
                vec!["f @ 2"],
            ),
            (
                "#[cfg(test)]\nfn f() {}\n#[cfg(not(test))]\nfn f() {}",
                vec!["f @ 4"],
            ),
            // The same beside a namesake outside that module.
            (
                "mod x {\n#[cfg(not(test))]\nfn f() {}\n#[cfg(test)]\nfn f() {}\n}\nfn f() {}",
                vec!["f @ 7", "x::f @ 3"],
            ),
            (
                "fn f() {}\nmod x {\n#[cfg(test)]\nfn f() {}\n#[cfg(not(test))]\nfn f() {}\n}",
                vec!["f @ 1", "x::f @ 6"],
            ),
            // Inline modules (0806): the first keeps the bare name.
            (
                "mod a {\nfn f() {}\n}\nmod b {\nfn f() {}\nmod c {\nfn f() {}\n}\n}",
                vec!["b::c::f @ 7", "b::f @ 5", "f @ 2"],
            ),
            // Unless the file has one outside any.
            (
                "mod a {\nfn f() {}\n}\nfn f() {}\nmod b {\nfn f() {}\n}",
                vec!["a::f @ 2", "b::f @ 6", "f @ 4"],
            ),
            // One that only tests have comes after the others.
            (
                "#[test]\nfn f() {}\nmod a {\nfn f() {}\n}\nmod b {\nfn f() {}\n}",
                vec!["b::f @ 7", "f @ 4"],
            ),
            // For several builds, beside one for all.
            (
                "fn f() {}\n#[cfg(unix)]\nmod imp {\nfn f() {}\n}\n#[cfg(windows)]\nmod imp {\nfn f() {}\n}",
                vec!["f @ 1", "imp::f @ 8"],
            ),
            // Inside functions of modules.
            (
                "mod a {\nfn g() {\nfn f() {}\n}\n}\nmod b {\nfn f() {}\n}",
                vec!["a::g::f @ 3", "f @ 7", "g @ 2"],
            ),
            // The methods of a type of the same name.
            (
                "impl S {\nfn new() {}\n}\n#[cfg(test)]\nmod tests {\nimpl S {\nfn new() {}\n}\n}",
                vec!["S @ 1", "S.new @ 2", "tests::S @ 6"],
            ),
            // Without a namesake outside the tests, every name stays.
            (
                "fn g() {}\n#[cfg(test)]\nmod tests {\nfn f() {}\n}",
                vec!["f @ 4", "g @ 1"],
            ),
            // A namesake inside a function outside the tests.
            (
                "fn g() {\nfn f() {}\n}\n#[cfg(test)]\nmod tests {\nfn f() {}\n}",
                vec!["g @ 1", "g::f @ 2", "tests::f @ 6"],
            ),
            (
                "#[cfg(test)]\nmod a {\nfn f() {}\n}\n#[cfg(test)]\nmod b {\nfn f() {}\n}",
                vec!["b::f @ 7", "f @ 3"],
            ),
            (
                "#[cfg(unix)]\nmod a {\nfn f() {}\n}\n#[cfg(windows)]\nmod b {\nfn f() {}\n}",
                vec!["f @ 7"],
            ),
        ] {
            assert_eq!(rows(content), expected, "{content}");
        }
    }
}
