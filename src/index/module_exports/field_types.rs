//! The fields that the interfaces, classes and object type aliases of a script
//! declare with a class or interface as their written type (0912), for the
//! `#field:` rows of [`super::rows`].
//!
//! A type is read by the names of its own file. What such a name is in another
//! file is asked when the links are made.

use super::returns::{Types, type_names};
use super::{GIVEN_FIELD, GIVEN_FIELD_AS, parts, text};
use crate::index::call_graph::{object_type_of, script_type_of};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use tree_sitter::Node;

/// So many object types written inside one another are read.
const MAX_NESTED: usize = 5;

/// What one name declares, over all its declarations.
#[derive(Default)]
struct Owner {
    /// By field the line of its type, `None` when it says no one class.
    fields: BTreeMap<String, Option<String>>,
    /// What it extends, as the lines of its row.
    bases: BTreeSet<String>,
}

struct Read<'c, 't> {
    content: &'c str,
    types: &'t Types<'c>,
    owners: BTreeMap<String, Owner>,
}

/// `(key, lines)` of each row.
pub(super) fn script_fields(root: Node, content: &str) -> Vec<(String, String)> {
    if !["interface", "class", "type"]
        .into_iter()
        .any(|word| content.contains(word))
    {
        return Vec::new();
    }
    let all = parts(root);
    let statements: Vec<Node> = all
        .iter()
        .filter_map(|statement| match statement.kind() {
            "export_statement" => statement.child_by_field_name("declaration"),
            _ => Some(*statement),
        })
        .filter_map(|statement| match statement.kind() {
            "ambient_declaration" => parts(statement).first().copied(),
            _ => Some(statement),
        })
        .collect();
    let mut types = Types::new();
    for &statement in &statements {
        type_names(statement, content, &mut types);
    }
    // An alias of an object type has fields too, but no methods.
    for &statement in &statements {
        if statement.kind() == "type_alias_declaration"
            && let Some(name) = statement.child_by_field_name("name")
            && statement
                .child_by_field_name("value")
                .and_then(|value| object_type_of(value, content))
                .is_some()
        {
            let name = text(name, content);
            types.insert(name, Some(format!("shape\t{name}")));
        }
    }
    let mut read = Read {
        content,
        types: &types,
        owners: BTreeMap::new(),
    };
    for &statement in &statements {
        read.declaration(statement);
    }
    let mut rows = exported_as(&all, content, &types);
    for (name, owner) in read.owners {
        let climbs = !owner.bases.is_empty();
        let mut lines: Vec<String> = owner
            .fields
            .into_iter()
            .filter_map(|(field, line)| match line {
                Some(line) => Some(format!("{field}\t{line}")),
                // The name stops the way to what is above.
                None => climbs.then_some(field),
            })
            .collect();
        lines.extend(owner.bases);
        if !lines.is_empty() {
            rows.push((format!("{GIVEN_FIELD}{name}"), lines.join("\n")));
        }
    }
    rows
}

/// The names under which the file gives out a type that it declares, where the
/// name alone does not find it: another name, and in a file with `export *`
/// every name, as its own declaration goes before a star.
fn exported_as(statements: &[Node], content: &str, types: &Types) -> Vec<(String, String)> {
    // Also a type without a field, and an alias of another form.
    let declared = |name: &str| {
        types.get(name).is_some_and(|line| {
            !line
                .as_deref()
                .is_some_and(|line| line.starts_with("from\t"))
        })
    };
    let star = statements.iter().any(|statement| {
        let mut cursor = statement.walk();
        statement.kind() == "export_statement"
            && statement
                .children(&mut cursor)
                .any(|child| child.kind() == "*")
    });
    let mut found = BTreeMap::new();
    for statement in statements {
        if statement.kind() != "export_statement" {
            continue;
        }
        let mut cursor = statement.walk();
        let default = statement
            .children(&mut cursor)
            .any(|child| child.kind() == "default");
        let mut give = |exported: &str, local: &str| {
            if declared(local) && (star || exported != local) {
                found.insert(format!("{GIVEN_FIELD_AS}{exported}"), local.to_string());
            }
        };
        let declaration = statement.child_by_field_name("declaration");
        if let Some(name) = declaration.and_then(|of| of.child_by_field_name("name")) {
            let name = text(name, content);
            give(if default { "default" } else { name }, name);
        }
        if default && let Some(value) = statement.child_by_field_name("value") {
            give("default", text(value, content));
        }
        if statement.child_by_field_name("source").is_some() {
            continue;
        }
        for clause in parts(*statement) {
            if clause.kind() != "export_clause" {
                continue;
            }
            for specifier in parts(clause) {
                if let Some(name) = specifier.child_by_field_name("name") {
                    let exported = specifier.child_by_field_name("alias").unwrap_or(name);
                    give(text(exported, content), text(name, content));
                }
            }
        }
    }
    found.into_iter().collect()
}

/// The type parameters of `node`.
fn parameters<'c>(node: Node, content: &'c str) -> HashSet<&'c str> {
    node.child_by_field_name("type_parameters")
        .into_iter()
        .flat_map(parts)
        .filter_map(|parameter| parameter.child_by_field_name("name"))
        .map(|name| text(name, content))
        .collect()
}

impl<'c> Read<'c, '_> {
    fn declaration(&mut self, node: Node) {
        let content = self.content;
        let Some(name) = node.child_by_field_name("name") else {
            return;
        };
        let name = text(name, content);
        let hidden = parameters(node, content);
        match node.kind() {
            "class_declaration" | "abstract_class_declaration" | "interface_declaration" => {
                if let Some(body) = node.child_by_field_name("body") {
                    self.members(name, body, &hidden, 0);
                }
                self.bases(name, node, &hidden);
            }
            "type_alias_declaration" => {
                if let Some(body) = node
                    .child_by_field_name("value")
                    .and_then(|value| object_type_of(value, content))
                {
                    self.members(name, body, &hidden, 0);
                }
            }
            _ => {}
        }
    }

    fn bases(&mut self, owner: &str, node: Node, hidden: &HashSet<&str>) {
        let content = self.content;
        let mut written = Vec::new();
        for part in parts(node) {
            match part.kind() {
                "extends_type_clause" => {
                    written.extend(parts(part).into_iter().map(|base| match base.kind() {
                        "generic_type" => base.child_by_field_name("name"),
                        _ => Some(base),
                    }));
                }
                "class_heritage" => {
                    let clauses = parts(part).into_iter();
                    for clause in clauses.filter(|clause| clause.kind() == "extends_clause") {
                        written.push(clause.child_by_field_name("value"));
                    }
                }
                _ => {}
            }
        }
        for base in written {
            let line = base
                .filter(|base| matches!(base.kind(), "identifier" | "type_identifier"))
                .map(|base| text(base, content))
                .filter(|base| !hidden.contains(base))
                .and_then(|base| self.types.get(base)?.as_deref())
                .unwrap_or("?");
            let line = format!("^\t{line}");
            self.owners
                .entry(owner.to_string())
                .or_default()
                .bases
                .insert(line);
        }
    }

    /// The fields of the body of `owner`.
    fn members(&mut self, owner: &str, body: Node, hidden: &HashSet<&str>, depth: usize) {
        for member in parts(body) {
            let mut cursor = member.walk();
            if member
                .children(&mut cursor)
                .any(|child| child.kind() == "static")
            {
                continue;
            }
            let Some(name) = member.child_by_field_name("name") else {
                continue;
            };
            match member.kind() {
                "property_signature" | "public_field_definition" => {
                    let written = member.child_by_field_name("type");
                    self.field(owner, name, written, hidden, depth);
                }
                "method_definition" | "method_signature" | "abstract_method_signature" => {
                    if text(name, self.content) != "constructor" {
                        self.field(owner, name, None, hidden, depth);
                        continue;
                    }
                    // `constructor(private repo: Repo)` declares a field.
                    let Some(list) = member.child_by_field_name("parameters") else {
                        continue;
                    };
                    for parameter in parts(list) {
                        let mut cursor = parameter.walk();
                        let property = parameter.children(&mut cursor).any(|part| {
                            matches!(part.kind(), "accessibility_modifier" | "readonly")
                        });
                        if property && let Some(name) = parameter.child_by_field_name("pattern") {
                            let written = parameter.child_by_field_name("type");
                            self.field(owner, name, written, hidden, depth);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// One declaration of the field `name` with the type annotation `written`.
    fn field(
        &mut self,
        owner: &str,
        name: Node,
        written: Option<Node>,
        hidden: &HashSet<&str>,
        depth: usize,
    ) {
        if !matches!(
            name.kind(),
            "identifier" | "property_identifier" | "private_property_identifier"
        ) {
            return;
        }
        let name = text(name, self.content);
        let written = written
            .filter(|annotation| annotation.kind() == "type_annotation")
            .and_then(|annotation| parts(annotation).first().copied());
        let line = written.and_then(|written| self.line(owner, name, written, hidden, depth));
        let fields = &mut self.owners.entry(owner.to_string()).or_default().fields;
        match fields.get_mut(name) {
            Some(old) if *old != line => *old = None,
            Some(_) => {}
            None => {
                fields.insert(name.to_string(), line);
            }
        }
    }

    fn line(
        &mut self,
        owner: &str,
        name: &str,
        written: Node,
        hidden: &HashSet<&str>,
        depth: usize,
    ) -> Option<String> {
        // An object type in place is a type of its own, `Ctx.nested`.
        if let Some(body) = object_type_of(written, self.content) {
            if depth >= MAX_NESTED {
                return None;
            }
            let inner = format!("{owner}.{name}");
            self.members(&inner, body, hidden, depth + 1);
            return Some(format!("shape\t{inner}"));
        }
        let (class, _) = script_type_of(written, self.content)?;
        if hidden.contains(class) {
            return None;
        }
        self.types.get(class)?.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows of the TypeScript `content`, as `key=lines`.
    fn rows(content: &str) -> Vec<String> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            .expect("the grammar");
        let tree = crate::index::syntax_tree::parse(&mut parser, content).expect("a tree");
        script_fields(tree.root_node(), content)
            .into_iter()
            .map(|(key, lines)| {
                let lines = lines.replace('\t', " ").replace('\n', "; ");
                format!("{key}={lines}")
            })
            .collect()
    }

    #[test]
    fn a_field_with_a_class_as_its_type_has_a_line() {
        let content = "\
import type { Far } from './far';
class Kit {}
export interface Ctx {
    kit: Kit;
    maybe?: Kit | null;
    far: Far<string>;
    nested: { kit: Kit; n: number };
    n: number;
    cb: () => Kit;
    both: Kit | Far;
    whole: Partial<Kit>;
    [key: string]: unknown;
}
type Shape = { kit: Kit; ctx: Ctx; other: Alias };
type Alias = Kit;
export class Holder {
    static kept: Kit;
    own: Kit;
    constructor(private readonly log: Kit, plain: Kit) {}
}
";
        assert_eq!(
            rows(content),
            [
                "#field:Ctx=far from ./far Far; kit class Kit; maybe class Kit; \
                 nested shape Ctx.nested",
                "#field:Ctx.nested=kit class Kit",
                "#field:Holder=log class Kit; own class Kit",
                "#field:Shape=ctx class Ctx; kit class Kit",
            ]
        );
    }

    #[test]
    fn a_type_that_extends_keeps_all_its_names() {
        let content = "\
import { Base } from './base';
class Kit {}
interface Sub extends Base<Kit>, ns.Other { kit: Kit; n: number; go(): void }
";
        assert_eq!(
            rows(content),
            ["#field:Sub=go; kit class Kit; n; ^ ?; ^ from ./base Base"]
        );
    }

    #[test]
    fn a_field_that_is_declared_twice_or_by_a_type_parameter_says_nothing() {
        for content in [
            "class A {} class B {} interface C { f: A } interface C { f: B }",
            "class T {} interface C<T> { f: T }",
            "class A {} interface C { f(): A }",
            "interface C { f: Global }",
            "enum E {} interface C { f: E }",
        ] {
            assert!(rows(content).is_empty(), "{content}");
        }
    }

    #[test]
    fn a_type_that_is_given_out_under_another_name_says_so() {
        let content = "\
class Kit {}
export default interface Ctx { kit: Kit }
interface Other { kit: Kit }
export { Other as Renamed };
";
        assert_eq!(
            rows(content),
            [
                "#fieldas:Renamed=Other",
                "#fieldas:default=Ctx",
                "#field:Ctx=kit class Kit",
                "#field:Other=kit class Kit",
            ]
        );
    }
}
