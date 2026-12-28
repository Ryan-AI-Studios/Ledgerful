//! Every place where a JavaScript, TypeScript, Python or Rust file names another
//! file to load (0820). The bindings of the index leave out side-effect imports,
//! `export .. from`, `require` and `import()`, so a file that is gone needs a
//! read of its own. Where a name leads is for `resolve` to say.

use crate::index::languages::typescript::select_ts_language;
use crate::index::module_exports::suppresses;
use crate::index::resolve::{Family, file_family};
use std::path::Path;
use tree_sitter::{Language, Node, Parser};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Import {
    /// The specifier of a script, as written.
    Script(String),
    /// A Python module as written, with its leading dots.
    Python(String),
    /// `from module import name`, where `name` can be a module of its own.
    PythonName { module: String, name: String },
    /// `mod name;`
    RustMod(String),
    /// `#[path = "relative"] mod name;`
    RustPath { name: String, relative: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ImportSite {
    pub import: Import,
    /// The place may fail on purpose: a `try`, or `with suppress(..)`.
    pub guarded: bool,
    /// The names that a script takes by name from the module (0821): `x` of
    /// `import { x as y }`, `export { x } from` and `const { x } = require(..)`,
    /// and `default` of `import x`. A Python import has its name in [`Import`].
    pub names: Vec<String>,
}

/// The imports of `content`. Empty for another language and for a file that
/// cannot be parsed.
pub(crate) fn import_sites(path: &str, content: &str) -> Vec<ImportSite> {
    let (family, language): (Family, Language) = match file_family(path) {
        Some(Family::Script) => (Family::Script, select_ts_language(Some(Path::new(path)))),
        Some(Family::Python) => (Family::Python, tree_sitter_python::LANGUAGE.into()),
        Some(Family::Rust) => (Family::Rust, tree_sitter_rust::LANGUAGE.into()),
        _ => return Vec::new(),
    };
    let mut parser = Parser::new();
    if parser.set_language(&language).is_err() {
        return Vec::new();
    }
    let Ok(tree) = crate::index::syntax_tree::parse(&mut parser, content) else {
        return Vec::new();
    };
    let mut sites = Vec::new();
    if family == Family::Rust {
        rust_modules(tree.root_node(), content, &mut sites);
        return sites;
    }
    // Without recursion: a tree can nest deeper than the stack.
    let mut nodes = vec![(tree.root_node(), false)];
    while let Some((node, guarded)) = nodes.pop() {
        let inner = if family == Family::Python {
            python_node(node, content, guarded, &mut sites)
        } else {
            script_node(node, content, guarded, &mut sites)
        };
        let mut cursor = node.walk();
        nodes.extend(node.children(&mut cursor).map(|child| (child, inner)));
    }
    sites
}

fn text<'c>(node: Node, content: &'c str) -> &'c str {
    content.get(node.byte_range()).unwrap_or_default()
}

/// The value of a string without escapes.
fn string_value<'c>(node: Node, content: &'c str) -> Option<&'c str> {
    if node.kind() != "string" {
        return None;
    }
    let written = text(node, content);
    let value = written.get(1..written.len().checked_sub(1)?)?;
    (!value.contains('\\')).then_some(value)
}

/// Read one node of a script. Says whether what is below it may fail on purpose.
fn script_node(node: Node, content: &str, guarded: bool, sites: &mut Vec<ImportSite>) -> bool {
    let mut add = |module: &str, guarded: bool, names: Vec<String>| {
        sites.push(ImportSite {
            import: Import::Script(module.to_string()),
            guarded,
            names,
        });
    };
    match node.kind() {
        "try_statement" => return true,
        // `import('./x').catch(..)`
        "member_expression" => {
            let property = node.child_by_field_name("property");
            if property.is_some_and(|property| text(property, content) == "catch") {
                return true;
            }
        }
        "import_statement" | "export_statement" | "import_require_clause" => {
            let source = node.child_by_field_name("source");
            if let Some(module) = source.and_then(|source| string_value(source, content)) {
                add(module, guarded, named(node, content));
            }
        }
        "call_expression" => {
            let loads = node
                .child_by_field_name("function")
                .is_some_and(|function| {
                    function.kind() == "import" || text(function, content) == "require"
                });
            if loads && let Some(arguments) = node.child_by_field_name("arguments") {
                let mut cursor = arguments.walk();
                let first = arguments
                    .named_children(&mut cursor)
                    .find(|child| child.kind() != "comment");
                if let Some(module) = first.and_then(|first| string_value(first, content)) {
                    add(module, guarded, taken(node, content));
                }
            }
        }
        _ => {}
    }
    guarded
}

/// The names that an `import` or an `export .. from` takes.
fn named(statement: Node, content: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut add = |specifier: Node| {
        if let Some(name) = specifier.child_by_field_name("name") {
            let name = string_value(name, content).unwrap_or_else(|| text(name, content));
            names.push(name.to_string());
        }
    };
    let mut defaults = false;
    let mut cursor = statement.walk();
    for clause in statement.named_children(&mut cursor) {
        let mut inner = clause.walk();
        for part in clause.named_children(&mut inner) {
            match (clause.kind(), part.kind()) {
                ("export_clause", "export_specifier") => add(part),
                ("import_clause", "identifier") => defaults = true,
                ("import_clause", "named_imports") => {
                    let mut specifiers = part.walk();
                    part.named_children(&mut specifiers)
                        .filter(|specifier| specifier.kind() == "import_specifier")
                        .for_each(&mut add);
                }
                _ => {}
            }
        }
    }
    if defaults {
        names.push("default".to_string());
    }
    names
}

/// The names that `const { a, b: c } = require(..)` takes. One with a default
/// value can be missing.
fn taken(call: Node, content: &str) -> Vec<String> {
    let requires = call
        .child_by_field_name("function")
        .is_some_and(|function| text(function, content) == "require");
    let pattern = call
        .parent()
        .filter(|parent| {
            requires
                && parent.kind() == "variable_declarator"
                && parent.child_by_field_name("value") == Some(call)
        })
        .and_then(|parent| parent.child_by_field_name("name"))
        .filter(|name| name.kind() == "object_pattern");
    let Some(pattern) = pattern else {
        return Vec::new();
    };
    let mut cursor = pattern.walk();
    pattern
        .named_children(&mut cursor)
        .filter_map(|property| match property.kind() {
            "shorthand_property_identifier_pattern" => Some(text(property, content)),
            "pair_pattern" => {
                let value = property.child_by_field_name("value")?;
                let key = property.child_by_field_name("key")?;
                (value.kind() != "assignment_pattern" && key.kind() != "computed_property_name")
                    .then(|| string_value(key, content).unwrap_or_else(|| text(key, content)))
            }
            _ => None,
        })
        .map(str::to_string)
        .collect()
}

/// Read one node of Python. Says whether what is below it may fail on purpose.
fn python_node(node: Node, content: &str, guarded: bool, sites: &mut Vec<ImportSite>) -> bool {
    let name_of = |child: Node| -> Option<String> {
        let dotted = match child.kind() {
            "dotted_name" => child,
            "aliased_import" => child.child_by_field_name("name")?,
            _ => return None,
        };
        Some(without_spaces(text(dotted, content)))
    };
    let mut add = |import: Import| {
        sites.push(ImportSite {
            import,
            guarded,
            names: Vec::new(),
        });
    };
    match node.kind() {
        "try_statement" => return true,
        "with_statement" => return guarded || suppresses(node, content),
        "import_statement" => {
            let mut cursor = node.walk();
            for module in node.named_children(&mut cursor).filter_map(name_of) {
                add(Import::Python(module));
            }
        }
        "import_from_statement" => {
            let Some(from) = node.child_by_field_name("module_name") else {
                return guarded;
            };
            let module = without_spaces(text(from, content));
            add(Import::Python(module.clone()));
            let mut cursor = node.walk();
            for name in node
                .children_by_field_name("name", &mut cursor)
                .filter_map(name_of)
            {
                add(Import::PythonName {
                    module: module.clone(),
                    name,
                });
            }
        }
        _ => {}
    }
    guarded
}

fn without_spaces(written: &str) -> String {
    written
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '\\')
        .collect()
}

/// The `mod name;` of the file itself. One inside an inline module or a macro
/// looks in a folder of its own and is left out.
fn rust_modules(root: Node, content: &str, sites: &mut Vec<ImportSite>) {
    let mut attributes: Vec<&str> = Vec::new();
    let mut cursor = root.walk();
    for node in root.named_children(&mut cursor) {
        match node.kind() {
            "attribute_item" => attributes.push(text(node, content)),
            "line_comment" | "block_comment" => {}
            kind => {
                if kind == "mod_item"
                    && node.child_by_field_name("body").is_none()
                    && let Some(name) = node.child_by_field_name("name")
                    && let Some(import) = rust_module(text(name, content), &attributes)
                {
                    sites.push(ImportSite {
                        import,
                        guarded: false,
                        names: Vec::new(),
                    });
                }
                attributes.clear();
            }
        }
    }
}

/// `None` when an attribute can send the module to a path that is not known.
fn rust_module(name: &str, attributes: &[&str]) -> Option<Import> {
    let mut import = Import::RustMod(name.to_string());
    for attribute in attributes {
        let bare = without_spaces(attribute);
        if bare.starts_with("#[path=") {
            // As written: a path can hold spaces.
            let (_, value) = attribute.split_once('=')?;
            let value = value.trim_end().strip_suffix(']')?.trim();
            let value = value.strip_prefix('r').unwrap_or(value);
            let relative = value.strip_prefix('"')?.strip_suffix('"')?;
            import = Import::RustPath {
                name: name.to_string(),
                relative: relative.to_string(),
            };
        } else if bare.starts_with("#[cfg_attr") && bare.contains("path=") {
            return None;
        }
    }
    Some(import)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script(module: &str, guarded: bool) -> ImportSite {
        ImportSite {
            import: Import::Script(module.to_string()),
            guarded,
            names: Vec::new(),
        }
    }

    #[test]
    fn a_script_names_files_in_many_ways() {
        let text = "import a from './a';\nimport './b';\nimport type { T } from './c';\n\
            export * from './d';\nexport { x } from './e';\nconst f = require('./f');\n\
            const g = () => import('./g');\ntry { require('./h'); } catch (e) {}\n\
            import('./i').catch(() => null);\n// import './no';\nconst s = \"require('./no')\";\n";
        let mut found = import_sites("x.ts", text);
        // The names have a test of their own.
        found.iter_mut().for_each(|site| site.names.clear());
        found.sort_by_key(|site| format!("{:?}", site.import));
        let mut expected: Vec<ImportSite> = ["./a", "./b", "./c", "./d", "./e", "./f", "./g"]
            .iter()
            .map(|module| script(module, false))
            .collect();
        expected.extend([script("./h", true), script("./i", true)]);
        assert_eq!(found, expected);
    }

    #[test]
    fn python_modules_and_names_with_their_guards() {
        let text = "import a, b.c as d\nfrom .. import e\ntry:\n    import f\nexcept ImportError:\n    pass\n";
        let found = import_sites("x.py", text);
        let has = |import: Import, guarded: bool| {
            found
                .iter()
                .any(|site| site.import == import && site.guarded == guarded)
        };
        assert!(has(Import::Python("a".into()), false), "{found:?}");
        assert!(has(Import::Python("b.c".into()), false), "{found:?}");
        assert!(has(Import::Python("..".into()), false), "{found:?}");
        let name = Import::PythonName {
            module: "..".into(),
            name: "e".into(),
        };
        assert!(has(name, false), "{found:?}");
        assert!(has(Import::Python("f".into()), true), "{found:?}");
    }

    #[test]
    fn a_script_takes_names_in_many_ways() {
        let text = "import d, { a, b as c } from './a';\nimport type { T } from './b';\n\
            export { x as y, default } from './c';\nconst { e, f: g, h = 1, ...i } = require('./d');\n\
            import * as ns from './e';\nexport * from './f';\n";
        let mut found: Vec<(Import, Vec<String>)> = import_sites("x.ts", text)
            .into_iter()
            .map(|mut site| {
                site.names.sort();
                (site.import, site.names)
            })
            .collect();
        found.sort_by_key(|site| format!("{:?}", site.0));
        let expected: Vec<(Import, Vec<String>)> = [
            ("./a", &["a", "b", "default"][..]),
            ("./b", &["T"]),
            ("./c", &["default", "x"]),
            ("./d", &["e", "f"]),
            ("./e", &[]),
            ("./f", &[]),
        ]
        .iter()
        .map(|(module, names)| {
            let names = names.iter().map(|name| name.to_string()).collect();
            (Import::Script(module.to_string()), names)
        })
        .collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn rust_modules_of_the_file_itself() {
        let text = "mod a;\n#[path = \"other.rs\"]\nmod b;\nmod c { mod d; }\n\
            #[cfg_attr(unix, path = \"u.rs\")]\nmod e;\n#[path = r\"my dir/f.rs\"]\nmod f;\n";
        let found: Vec<Import> = import_sites("src/lib.rs", text)
            .into_iter()
            .map(|site| site.import)
            .collect();
        assert_eq!(
            found,
            [
                Import::RustMod("a".into()),
                Import::RustPath {
                    name: "b".into(),
                    relative: "other.rs".into()
                },
                Import::RustPath {
                    name: "f".into(),
                    relative: "my dir/f.rs".into()
                },
            ]
        );
    }
}
