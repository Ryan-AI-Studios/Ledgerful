//! A function inside a function can have the name of another one of its file.
//! The index keeps one row per name and kind of a file, so such namesakes are
//! told apart by what is around them: `one::help` (0796).

use crate::index::resolve::Around;
use crate::index::symbols::{Symbol, SymbolKind};
use std::cmp::Reverse;
use std::collections::HashMap;

/// What an item is to the items inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Holder {
    Module,
    /// A function or a method.
    Function,
}

pub(crate) struct Item<'a> {
    pub(crate) holder: Holder,
    pub(crate) name: &'a str,
    /// The type of a method.
    pub(crate) type_name: Option<&'a str>,
    /// Bytes, the end exclusive.
    pub(crate) span: (i64, i64),
}

struct Entry<'a> {
    item: Item<'a>,
    /// The item right around this one.
    parent: Option<usize>,
}

/// The modules and functions of a file by where they are.
pub(crate) struct Nesting<'a> {
    /// By start, an outer item before what it holds.
    entries: Vec<Entry<'a>>,
}

impl<'a> Nesting<'a> {
    pub(crate) fn new(items: impl IntoIterator<Item = Item<'a>>) -> Self {
        let mut items: Vec<Item<'a>> = items.into_iter().collect();
        items.sort_by_key(|item| (item.span.0, Reverse(item.span.1)));
        let mut entries: Vec<Entry<'a>> = Vec::with_capacity(items.len());
        for item in items {
            let mut parent = entries.len().checked_sub(1);
            while let Some(i) = parent
                && entries[i].item.span.1 < item.span.1
            {
                parent = entries[i].parent;
            }
            entries.push(Entry { item, parent });
        }
        Self { entries }
    }

    /// What is around the byte `at`.
    pub(crate) fn around(&self, at: i64) -> Around {
        let mut open = self.last_before(at);
        while let Some(i) = open
            && self.entries[i].item.span.1 <= at
        {
            open = self.entries[i].parent;
        }
        self.chain(open).0
    }

    /// The last item that starts at or before the byte `at`.
    fn last_before(&self, at: i64) -> Option<usize> {
        self.entries
            .partition_point(|entry| entry.item.span.0 <= at)
            .checked_sub(1)
    }

    /// The functions, with the modules and types, around the item of `span`;
    /// `None` when no function is.
    fn owner(&self, span: (i64, i64)) -> Option<String> {
        let mut open = self.last_before(span.0);
        while let Some(i) = open
            && (self.entries[i].item.span.1 < span.1 || self.entries[i].item.span == span)
        {
            open = self.entries[i].parent;
        }
        let (around, in_function) = self.chain(open);
        in_function.then_some(around.scope)
    }

    /// What `open` and the items around it are, and whether one is a function.
    fn chain(&self, mut open: Option<usize>) -> (Around, bool) {
        let mut chain = Vec::new();
        while let Some(i) = open {
            chain.push(&self.entries[i].item);
            open = self.entries[i].parent;
        }
        let mut modules = Vec::new();
        let mut scope = Vec::new();
        let mut in_function = false;
        for item in chain.into_iter().rev() {
            match item.holder {
                Holder::Module => modules.push(item.name),
                Holder::Function => {
                    in_function = true;
                    scope.extend(item.type_name);
                }
            }
            scope.push(item.name);
        }
        let around = Around {
            modules: modules.join("::"),
            scope: scope.join("::"),
        };
        (around, in_function)
    }
}

/// `Type` of the method `Type.name`. The function `src.app.default` is a default
/// export, named after its file.
pub(crate) fn type_of_method<'a>(
    name: &str,
    qualified_name: &'a str,
    kind: &str,
) -> Option<&'a str> {
    if name == "default" && kind == "Function" {
        return None;
    }
    qualified_name.strip_suffix(name)?.strip_suffix('.')
}

fn span(symbol: &Symbol) -> Option<(i64, i64)> {
    Some((symbol.byte_start?.into(), symbol.byte_end?.into()))
}

fn item(symbol: &Symbol) -> Option<Item<'_>> {
    let holder = match symbol.kind {
        SymbolKind::Module => Holder::Module,
        SymbolKind::Function | SymbolKind::Method => Holder::Function,
        _ => return None,
    };
    let qualified_name = symbol.qualified_name.as_deref().unwrap_or(&symbol.name);
    Some(Item {
        holder,
        name: &symbol.name,
        type_name: type_of_method(&symbol.name, qualified_name, symbol.kind.as_str()),
        span: span(symbol)?,
    })
}

/// Where a row would hold items with different functions around them, give each
/// that is inside a function its own name. Twins with the same functions around
/// them still share a row, and a name without a namesake stays.
pub(crate) fn name_namesakes(symbols: &mut [Symbol]) {
    let nesting = Nesting::new(symbols.iter().filter_map(item));
    let owners: Vec<Option<String>> = symbols
        .iter()
        .map(|symbol| {
            let nested = symbol.kind == SymbolKind::Function && symbol.qualified_name.is_none();
            nested
                .then(|| span(symbol))
                .flatten()
                .and_then(|span| nesting.owner(span))
        })
        .collect();
    let mut rows: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
    for (i, symbol) in symbols.iter().enumerate() {
        let name = symbol.qualified_name.as_ref().unwrap_or(&symbol.name);
        rows.entry((name, symbol.kind.as_str()))
            .or_default()
            .push(i);
    }
    let renamed: Vec<usize> = rows
        .into_values()
        .filter(|row| row.iter().any(|i| owners[*i] != owners[row[0]]))
        .flatten()
        .collect();
    for i in renamed {
        if let Some(owner) = &owners[i] {
            let symbol = &mut symbols[i];
            symbol.qualified_name = Some(format!("{owner}::{}", symbol.name));
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::index::languages::parse_symbols;
    use crate::index::symbols::SymbolKind;
    use std::collections::BTreeMap;
    use std::path::Path;

    /// `qualified name @ line` of every function row, as the index stores them.
    fn rows(file: &str, content: &str) -> Vec<String> {
        let symbols = parse_symbols(Path::new(file), content).unwrap().unwrap();
        let mut rows = BTreeMap::new();
        for symbol in symbols {
            if matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method) {
                let name = symbol.qualified_name.unwrap_or(symbol.name);
                rows.insert((name, symbol.kind.as_str()), symbol.line_start.unwrap());
            }
        }
        rows.into_iter()
            .map(|((name, _), line)| format!("{name} @ {line}"))
            .collect()
    }

    /// Any number of functions with a `help` inside, with and without one
    /// outside: only namesakes that meet get longer names.
    #[test]
    fn helpers_of_one_name_get_their_owner_only_where_they_meet() {
        // File, `help` outside, a function `{}` with a `help`, lines of the two.
        let languages = [
            (
                "a.rs",
                "fn help() {}\n",
                "fn {}() {\nfn help() {}\n}\n",
                1,
                3,
            ),
            (
                "a.ts",
                "function help() {}\n",
                "function {}() {\nfunction help() {}\n}\n",
                1,
                3,
            ),
            (
                "a.js",
                "const help = () => 0;\n",
                "const {} = () => {\nconst help = () => 1;\n};\n",
                1,
                3,
            ),
            (
                "a.py",
                "def help():\n    pass\n",
                "def {}():\n    def help():\n        pass\n",
                2,
                3,
            ),
        ];
        for (file, outside, holder, outside_lines, holder_lines) in languages {
            for owners in 0..=3 {
                for with_outside in [false, true] {
                    let mut content = String::new();
                    let mut line = 1;
                    let mut expected = Vec::new();
                    let meet = owners + usize::from(with_outside) > 1;
                    if with_outside {
                        content.push_str(outside);
                        expected.push("help @ 1".to_string());
                        line += outside_lines;
                    }
                    let mut alone = None;
                    for i in 0..owners {
                        content.push_str(&holder.replacen("{}", &format!("f{i}"), 1));
                        if meet {
                            expected.push(format!("f{i}::help @ {}", line + 1));
                        } else {
                            alone = Some(format!("help @ {}", line + 1));
                        }
                        line += holder_lines;
                    }
                    expected.extend(alone);
                    let mut found = rows(file, &content);
                    found.retain(|row| row.contains("help"));
                    expected.sort();
                    found.sort();
                    assert_eq!(found, expected, "{file}\n{content}");
                }
            }
        }
    }

    #[test]
    fn an_owner_is_every_function_and_type_around() {
        for (file, content, expected) in [
            (
                "a.rs",
                "fn a() {\nfn help() {\nfn help() {}\n}\n}",
                vec!["a::help @ 2", "a::help::help @ 3"],
            ),
            // Twins of one owner share their row.
            (
                "a.rs",
                "fn a() {\n#[cfg(unix)]\nfn help() {}\n#[cfg(windows)]\nfn help() {}\n}",
                vec!["help @ 5"],
            ),
            (
                "a.rs",
                "fn help() {}\n#[cfg(test)]\nmod tests {\n#[test]\nfn t() {\nfn help() {}\n}\n}",
                vec!["help @ 1", "tests::t::help @ 6"],
            ),
            (
                "a.rs",
                "struct A;\nimpl A {\nfn run(&self) {\nfn help() {}\n}\n}\nstruct B;\nimpl B {\nfn run(&self) {\nfn help() {}\n}\n}",
                vec!["A::run::help @ 4", "B::run::help @ 10"],
            ),
            (
                "a.ts",
                "class A {\nrun() {\nfunction help() {}\n}\n}\nclass B {\nrun() {\nconst help = () => 1;\n}\n}",
                vec!["A::run::help @ 3", "B::run::help @ 8"],
            ),
            (
                "a.py",
                "class A:\n    def run(self):\n        def help():\n            pass\nclass B:\n    def run(self):\n        def help():\n            pass\n",
                vec!["A::run::help @ 3", "B::run::help @ 7"],
            ),
            (
                "a.rs",
                "impl Default for A {\nfn default() -> Self {\nfn help() {}\nA\n}\n}\nimpl Default for B {\nfn default() -> Self {\nfn help() {}\nB\n}\n}",
                vec!["A::default::help @ 3", "B::default::help @ 9"],
            ),
            (
                "a.ts",
                "class A {\ndefault() {\nfunction help() {}\n}\n}\nexport default () => {\nfunction help() {}\n};",
                vec!["A::default::help @ 3", "default::help @ 7"],
            ),
            // A method is no namesake of a function.
            (
                "a.py",
                "class A:\n    def help(self):\n        pass\ndef f():\n    def help():\n        pass\n",
                vec!["A.help @ 2", "help @ 5"],
            ),
        ] {
            let mut found = rows(file, content);
            found.retain(|row| row.contains("help"));
            assert_eq!(found, expected, "{content}");
        }
    }
}
