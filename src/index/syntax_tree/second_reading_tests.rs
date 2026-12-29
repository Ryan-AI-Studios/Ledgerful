//! 0826: forms that the grammar reads as errors, and what stays one.

use super::*;
use crate::index::import_sites::{Import, import_sites};
use crate::index::languages::typescript::select_ts_language;
use crate::index::module_exports::offered::sure_names;
use crate::index::syntax_tree::parse;
use std::path::Path;
use tree_sitter::Node;

fn parser_of(file: &str) -> Parser {
    let mut parser = Parser::new();
    parser
        .set_language(&select_ts_language(Some(Path::new(file))))
        .expect("grammar");
    parser
}

/// The tree that the grammar gives without a second reading.
fn first_tree(file: &str, text: &str) -> Tree {
    parser_of(file).parse(text, None).expect("tree")
}

fn tree_of(file: &str, text: &str) -> Tree {
    parse(&mut parser_of(file), text).expect("tree")
}

fn every(tree: &Tree) -> Vec<Node<'_>> {
    let mut found = Vec::new();
    let mut cursor = tree.walk();
    let mut nodes = vec![tree.root_node()];
    while let Some(node) = nodes.pop() {
        found.push(node);
        nodes.extend(node.children(&mut cursor));
    }
    found
}

/// The functions and classes with their rows, cut from `text`.
fn declared<'t>(tree: &Tree, text: &'t str) -> Vec<(&'t str, usize)> {
    let mut found: Vec<(&str, usize)> = every(tree)
        .iter()
        .filter(|node| matches!(node.kind(), "function_declaration" | "class_declaration"))
        .filter_map(|node| node.child_by_field_name("name"))
        .map(|name| (&text[name.byte_range()], name.start_position().row))
        .collect();
    found.sort_by_key(|(_, row)| *row);
    found
}

/// How many `import(..)` calls the tree holds.
fn loads(tree: &Tree) -> usize {
    every(tree)
        .iter()
        .filter(|node| node.kind() == "call_expression")
        .filter_map(|node| node.child_by_field_name("function"))
        .filter(|function| function.kind() == "import")
        .count()
}

/// Read `form` with a function and a class behind it.
fn check_read(file: &str, form: &str) {
    let text = format!("{form}\nexport function after() {{}}\nexport class Behind {{}}\n");
    let first = first_tree(file, &text);
    assert!(first.root_node().has_error(), "no error before: {form}");
    let tree = tree_of(file, &text);
    let root = tree.root_node();
    assert!(!root.has_error(), "{form}: {}", root.to_sexp());
    assert_eq!(root.end_byte(), text.len(), "{form}");

    let row = form.lines().count();
    let found = declared(&tree, &text);
    assert!(found.contains(&("after", row)), "{form}: {found:?}");
    assert!(found.contains(&("Behind", row + 1)), "{form}: {found:?}");

    let tsx = !file.ends_with(".ts");
    let next = neutral(text.as_bytes(), &faults(&first), tsx, Reach::Text).expect("replaced");
    assert!(same_shape(text.as_bytes(), &next), "{form}");
}

#[test]
fn a_type_star_export_is_read() {
    for form in [
        r#"export type * from "./x";"#,
        r#"export type * as n from "./x";"#,
        r#"export type /* c */ * from "./x";"#,
        "export type\n* from \"./x\";",
    ] {
        check_read("a.ts", form);
    }
}

#[test]
fn a_list_or_arguments_behind_an_import_type_are_read() {
    for form in [
        r#"let a: import("./x").Row[];"#,
        r#"let a: Array<import("./x").Row[]>;"#,
        r#"let a: import("./x").Row<string>;"#,
        r#"let a: import("./x").Row<string>[];"#,
        r#"let a: import("./x").Row<A, B>;"#,
        r#"let a: import("./x").Row<string>["y"];"#,
        r#"let a: import("./x").R[number][];"#,
        r#"function f(): import("./x").R[] {}"#,
        r#"let a = x as import("./x").Row[];"#,
        r#"type A = { [k in K]: import("./x").Row[] };"#,
        r#"let a: A<import("./x").B<typeof import("./y")>>[];"#,
        "let a: import('./x').ns.Row<\n  { a: 1; b: 2 },\n>;",
        r#"let a: (import("./x").A | B)[];"#,
        r#"let a: (import("./x").A) | B;"#,
        r#"let a: (import("./x").A<T> | B);"#,
        r#"let a: import("./x").Row [];"#,
        r#"let a: import("./x").Row <string>;"#,
        r#"let a: import("./x").default[];"#,
        r#"function f(a): a is import("./x").Row[] {}"#,
        "/* import(\"./c\").Row[] */ const s = 'import(\"./s\").Row[]';\nlet a: import(\"./x\").Row[];",
    ] {
        check_read("a.ts", form);
    }
}

/// The text of each type annotation, cut from the original, is what is written
/// there.
#[test]
fn a_type_keeps_its_whole_text() {
    for written in [
        r#"import("./x").Row[]"#,
        r#"import("./x").Row[ ]"#,
        r#"import("./x").Row<string>"#,
        r#"import("./x").Row<A, B>"#,
        r#"import("./x").R[number][]"#,
        r#"(import("./x").A | B)[]"#,
        r#"(import("./x").A) | B"#,
    ] {
        let text = format!("let a: {written};\n");
        let tree = tree_of("a.ts", &text);
        assert!(!tree.root_node().has_error(), "{written}");
        let found: Vec<&str> = every(&tree)
            .iter()
            .filter(|node| node.kind() == "type_annotation")
            .map(|node| &text[node.byte_range()])
            .collect();
        assert_eq!(found, [format!(": {written}")], "{written}");
    }
}

#[test]
fn typeof_import_as_a_type_argument_of_a_call_is_read() {
    for form in [
        r#"f(importOriginal<typeof import("../api")>());"#,
        r#"const a = await importOriginal<typeof import("../api")>();"#,
        "f(await o<\n  typeof import(\"../api\")\n>());",
        r#"f<import("./x").Row>();"#,
        r#"const [a] = useState<import("./x").Row[]>([]);"#,
        r#"const a = useRef<import("./x").Row[][] | null>(null);"#,
    ] {
        check_read("a.ts", form);
    }
}

#[test]
fn variance_marks_are_read() {
    for form in [
        "interface A<in out T> { a: T }",
        "interface A<out T> {}",
        "interface A<in T> {}",
        "type A<in T, out U> = (a: T) => U;",
        "interface A<T, /* c */ out U> {}",
        "interface A<\n  // c\n  out U = X> {}",
        "class A<in out T extends object = {}> {}",
        "type A<const in T> = T;",
    ] {
        check_read("a.ts", form);
    }
}

/// Type arguments behind an import are an expression that TypeScript knows too,
/// and the grammar reads it.
#[test]
fn an_instantiation_of_an_import_is_not_touched() {
    for text in [
        r#"const a = import("./x").Row<A, B>;"#,
        r#"const a = import("./x").Row<string>;"#,
    ] {
        let tree = tree_of("a.ts", text);
        assert!(!tree.root_node().has_error(), "{text}");
        assert_eq!(
            tree.root_node().to_sexp(),
            first_tree("a.ts", text).root_node().to_sexp(),
            "{text}"
        );
    }
}

#[test]
fn a_bare_ampersand_in_markup_is_read() {
    for markup in [
        "<p>Privacy & Telemetry</p>",
        "<p>a && b</p>",
        "<p>&</p>",
        "<p>a & b &amp; c &nbsp; &#123; d</p>",
        "<p><b>x</b> & <i>y</i></p>",
        "<p>{x} & {y}</p>",
        "<p>\n  Terms & Conditions, Q&A, A&B-C & D.\n</p>",
        r#"<a href="/x?a=1&b=2&c=3">x</a>"#,
        "<a href='&'>x</a>",
        r#"<p title="a&">x</p>"#,
        "<p>é & ü</p>",
        "<p>word<br />more & more<br /></p>",
        r#"<p onClick={() => go(1 > 0)} title="&">x</p>"#,
        "<>R&D</>",
        "<p>a &= b</p>",
    ] {
        let form = format!("export function Card() {{ return {markup}; }}");
        for file in ["a.tsx", "a.js"] {
            check_read(file, &form);
        }
        let tree = tree_of("a.tsx", &form);
        assert_eq!(declared(&tree, &form), [("Card", 0)], "{markup}");
        assert!(
            every(&tree).iter().any(|node| {
                matches!(node.kind(), "jsx_text" | "string")
                    && form[node.byte_range()].contains('&')
            }),
            "{markup}"
        );
    }
}

#[test]
fn many_bare_ampersands_are_read() {
    let form = "export function Card() {\n  return (\n    <div>\n      <a href='&'>x</a>\n      <p>x && y & z</p>\n      <a href='&'>x</a>\n      <h2>Privacy & Telemetry</h2>\n      <h2>Q&A, {six} & seven</h2>\n    </div>\n  );\n}\nexport const z = a & b;";
    check_read("a.tsx", form);
}

#[test]
fn a_bare_ampersand_behind_an_entity_or_a_semicolon_is_read() {
    for markup in [
        "<p>{x} Terms; & Conditions</p>",
        "<p>{x} a &nbsp; & b</p>",
        "<p>{x} a &#123; & b <br /></p>",
    ] {
        check_read(
            "a.tsx",
            &format!("export function Card() {{ return {markup}; }}"),
        );
    }
}

#[test]
fn an_operator_beside_bare_text_stays() {
    let text = "export function Card() {\n  return <p onClick={() => { if (b) { c() } d = e&f; g < h }}>Q&A & x</p>;\n}\n";
    let tree = tree_of("a.tsx", text);
    assert!(!tree.root_node().has_error());
    assert!(
        every(&tree)
            .iter()
            .any(|node| node.kind() == "binary_expression" && &text[node.byte_range()] == "e&f")
    );
}

#[test]
fn wrong_code_stays_an_error() {
    let ts = [
        "const a = ;",
        "export type * from ;",
        r#"export type * "./x";"#,
        "export type *;",
        r#"export type * as from "x";"#,
        r#"let a: import("./x").Row[;"#,
        r#"let a: import("./x").Row<;"#,
        r#"let a: import("./x").Row<string;"#,
        r#"let a: import("./x".Row[];"#,
        r#"let a: (import("./x").A | B)[;"#,
        r#"f<typeof import("./x")>(;"#,
        r#"a = b<typeof import("./x")>;"#,
        r#"let a: import("./x").Row[]; const b = ;"#,
        r#"f(import("./x").A, b); const a = ;"#,
        "interface A<in in T> {}",
        "interface A<out in T> {}",
        "f(a, in b);",
        "const a = [1, out B];",
        "x = a & & b;",
        "function f( {",
        r#"const a = import("./x").Row[];"#,
        r#"x = (import("./x").A)[];"#,
        "const a = import(\"./x\").Row[];\nlet b: import(\"./y\").B[];",
        "x = c ? a : import(\"./x\").Foo[0];\nconst d = ;",
        "interface A<out T> {}\nfor (const k in Obj) {}\nconst a = ;",
        "interface A<out T> {}\nx = \"k\" in Obj;\nconst a = ;",
    ];
    let tsx = [
        "const a = <p>x & y</div>;",
        "const a = <p>x & y;",
        "const a = <p>{x > &}</p>;",
        "const a = <p>{&}</p>;",
        "const a = <p>{a &}</p>;",
        "const a = <p a={&}>x</p>;",
        "if (a > &b) {}",
        "const a = & b;",
        "const a = <p>a & b } c</p>;",
        "const a = <p>{x && }</p>;",
        "x = a > & b < c;",
        "const a = (<p>x</p>",
    ];
    for (file, texts) in [("a.ts", ts.as_slice()), ("a.tsx", tsx.as_slice())] {
        for text in texts {
            let tree = tree_of(file, text);
            assert!(tree.root_node().has_error(), "{file}: {text}");
            assert_eq!(
                tree.root_node().to_sexp(),
                first_tree(file, text).root_node().to_sexp(),
                "{file}: {text}"
            );
        }
    }
}

#[test]
fn an_expression_beside_a_form_stays() {
    let text = "export type * from \"./y\";\nconst a = await import(\"./x\");\nx = c ? a : import(\"./x\").then(f);\ny = z < import(\"./x\").y;\nw = a & b;\nv = c ? a : import(\"./x\").Foo[0];\n";
    let tree = tree_of("a.ts", text);
    assert!(!tree.root_node().has_error());
    assert_eq!(loads(&tree), 4);
    assert!(every(&tree).iter().all(|node| node.kind() != "union_type"));
}

#[test]
fn an_import_type_and_a_load_keep_their_files() {
    let text = "let a: import(\"./t\").Row[];\nf(o<typeof import(\"./u\")>());\nconst b = import(\"./r\");\n";
    let modules: Vec<Import> = import_sites("a.ts", text)
        .into_iter()
        .map(|site| site.import)
        .collect();
    for module in ["./t", "./u", "./r"] {
        assert!(
            modules.contains(&Import::Script(module.to_string())),
            "{module}: {modules:?}"
        );
    }
}

#[test]
fn the_names_of_a_file_with_a_type_star_export_are_sure() {
    let names = sure_names(
        "a.ts",
        "export type * from \"./x\";\nexport const LIMIT = 1;\n",
    )
    .expect("read");
    assert!(names.contains("LIMIT"), "{names:?}");
}

#[test]
fn a_large_file_is_read() {
    let mut text = "const a = b & c && d < e;\n".repeat(20_000);
    text.push_str("export const f = <p>Q&A</p>;\n");
    let tree = tree_of("a.tsx", &text);
    assert!(!tree.root_node().has_error());
    assert_eq!(tree.root_node().end_byte(), text.len());
}
