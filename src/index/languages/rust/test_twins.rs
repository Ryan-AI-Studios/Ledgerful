//! A test may have the name of the function it tests (0783). The index keeps one
//! row per name and kind of a file, so the two need two names.

use super::symbols::cfg_attr_is_exact_test;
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
        for &item in above.iter().rev() {
            if item.kind() == "mod_item"
                && let Some(name) = item.child_by_field_name("name")
            {
                modules.extend(name.utf8_text(content.as_bytes()));
            }
            test |= matches!(item.kind(), "mod_item" | "impl_item" | "function_item")
                && is_test_only(item, around, content);
        }
        modules.reverse();
        Self {
            modules: modules.join("::"),
            test,
        }
    }

    /// Tell [`Symbol::is_in_tests`] about it.
    pub(super) fn mark(&self, metadata: &mut BTreeMap<String, String>) {
        if self.test {
            metadata.insert(META_IN_TESTS.to_string(), "true".to_string());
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
pub(super) fn separate(symbols: &mut [Symbol], places: &[Place]) {
    let nested: HashSet<(String, String)> = symbols
        .iter()
        .zip(places)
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
    }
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
                vec!["f @ 7"],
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
                vec!["f @ 7"],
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
