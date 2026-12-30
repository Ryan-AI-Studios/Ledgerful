use super::*;
use crate::index::languages::{extract_calls, parse_symbols};
use crate::index::references::extract_file_bindings;
use crate::index::resolve::{Imports, build_resolve_maps, file_facts, resolve_candidate_from_row};
use std::collections::HashMap;
use std::path::Path;

/// A file: its path and its text.
type File<'f> = (&'f str, &'f str);

/// The target of each call of `caller`, in the order of the text: the
/// qualified name of the target, or the status.
fn targets(project: &[File], caller: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    let mut metadata = Vec::new();
    let mut names = Vec::new();
    let mut bindings = HashMap::new();
    for (file_id, (path, text)) in project.iter().enumerate() {
        let file_id = file_id as i64;
        for symbol in parse_symbols(Path::new(path), text).unwrap().unwrap() {
            let qualified = symbol.qualified_name.clone().unwrap();
            // One row for the overloads of a name, as in the index.
            let kind = format!("{:?}", symbol.kind);
            let key = (file_id, qualified.clone(), kind.clone());
            if names.contains(&key) {
                continue;
            }
            let id = names.len() as i64;
            names.push(key);
            if !symbol.metadata.is_empty() {
                metadata.push((id, serde_json::to_string(&symbol.metadata).unwrap()));
            }
            candidates.push(resolve_candidate_from_row(
                id,
                file_id,
                symbol.name,
                qualified,
                kind,
            ));
        }
        let rows = extract_file_bindings(Path::new(path), text)
            .unwrap()
            .unwrap();
        bindings.insert(file_id, crate::index::bindings::bindings_to_map(&rows));
    }
    let ids: Vec<(i64, &str)> = project
        .iter()
        .enumerate()
        .map(|(id, file)| (id as i64, file.0))
        .collect();
    let mut index = ImportIndex::with_manifests(ids.iter().copied(), |_| None);
    index.read_java(metadata.iter().map(|(id, m)| (*id, Some(m.as_str()))));
    let files = file_facts(ids.iter().copied());
    let (by_bare, by_qualified) = build_resolve_maps(candidates);
    let caller_file_id = project.iter().position(|f| f.0 == caller).unwrap();
    let text = project[caller_file_id].1;
    let mut calls = extract_calls(Path::new(caller), text, &[]).unwrap();
    calls.sort_by_key(|call| call.at);
    let empty = HashMap::new();
    let modules = HashMap::new();
    calls
        .iter()
        .map(|call| {
            let input = ResolveInput {
                callee_name: &call.callee_name,
                caller_file_id: caller_file_id as i64,
                candidates_by_bare_name: &by_bare,
                candidates_by_qualified: &by_qualified,
                caller_module_path: None,
                caller_bindings: &empty,
                module_path_by_file: &modules,
                rust_method_call: None,
                files: &files,
                imports: Some(Imports {
                    index: &index,
                    bindings: &bindings,
                }),
                reach: None,
            };
            let found = resolve_java(&input, call).unwrap();
            match found.callee_symbol_id {
                Some(id) => names[id as usize].1.clone(),
                None => found.status.as_str().to_string(),
            }
        })
        .collect()
}

const NONE: &str = "UNRESOLVED";
const TWO: &str = "AMBIGUOUS";

#[test]
fn a_type_name_is_read_as_java_reads_it() {
    let main = r#"package a;
import b.Only;
import out.Gone;
import c.*;
class Main {
  static class Near { static void go() {} }
  void run() {
    Near.go();
    Same.go();
    Only.go();
    Gone.go();
    Star.go();
    Twice.go();
    c.Star.go();
    String.go();
    Outer.Inner.go();
  }
}"#;
    let project = [
        ("a/Main.java", main),
        (
            "a/Near.java",
            "package a; class Near { static void go() {} }",
        ),
        (
            "a/Same.java",
            "package a; class Same { static void go() {} }",
        ),
        (
            "a/Gone.java",
            "package a; class Gone { static void go() {} }",
        ),
        (
            "a/Outer.java",
            "package a; class Outer { static class Inner { static void go() {} } }",
        ),
        (
            "b/Only.java",
            "package b; public class Only { public static void go() {} }",
        ),
        (
            "c/Star.java",
            "package c; public class Star { public static void go() {} }",
        ),
        (
            "c/Twice.java",
            "package c; public class Twice { public static void go() {} }",
        ),
        (
            "d/c/Twice.java",
            "package c; public class Twice { public static void go() {} }",
        ),
        (
            "c/String.java",
            "package c; public class String { public static void go() {} }",
        ),
    ];
    assert_eq!(
        targets(&project, "a/Main.java"),
        [
            "a.Main.Near.go",
            "a.Same.go",
            "b.Only.go",
            NONE,
            "c.Star.go",
            TWO,
            "c.Star.go",
            NONE,
            "a.Outer.Inner.go",
        ]
    );
}

#[test]
fn private_fields_and_nested_types_are_not_inherited() {
    let outer = |private: &str| {
        format!(
            r#"package a;
import b.Entry;
class Outer {{
  Left x;
  static class Base {{
    {private} Right x;
    {private} static class Entry {{ static void go() {{}} }}
    void own() {{ x.go(); Entry.go(); }}
  }}
  class Inner extends Base {{
    void run() {{ x.go(); Entry.go(); }}
  }}
}}"#
        )
    };
    let left = "package a; class Left { void go() {} }";
    let right = "package a; class Right { void go() {} }";
    let entry = "package b; public class Entry { public static void go() {} }";
    let all = |private: &str| {
        let outer = outer(private);
        let project = [
            ("a/Outer.java", outer.as_str()),
            ("a/Left.java", left),
            ("a/Right.java", right),
            ("b/Entry.java", entry),
        ];
        targets(&project, "a/Outer.java")
    };
    let nested = "a.Outer.Base.Entry.go";
    assert_eq!(
        all("private"),
        ["a.Right.go", nested, "a.Left.go", "b.Entry.go"]
    );
    // Control: without `private` both are inherited.
    assert_eq!(
        all("protected"),
        ["a.Right.go", nested, "a.Right.go", nested]
    );
}

#[test]
fn a_variable_hides_a_type_and_the_innermost_declaration_wins() {
    let main = r#"package a;
class Main {
  Left field;
  void run(Left p, Object o) {
    p.go();
    field.go();
    this.field.go();
    Left.go();
    Left Right = null;
    Right.go();
    for (Right x : all()) { x.go(); }
    try (Right r = open()) { r.go(); } catch (Oops e) { e.go(); }
    if (o instanceof Right i && i.ok()) { i.go(); }
    var made = new Right();
    made.go();
    var got = p.go();
    got.go();
    run(field -> field.go());
  }
  void shadow(Right field) { field.go(); }
}"#;
    let project = [
        ("a/Main.java", main),
        ("a/Left.java", "package a; class Left { void go() {} }"),
        (
            "a/Right.java",
            "package a; class Right { void go() {} boolean ok() { return true; } }",
        ),
    ];
    assert_eq!(
        targets(&project, "a/Main.java"),
        [
            "a.Left.go",  // p
            "a.Left.go",  // field
            "a.Left.go",  // this.field
            "a.Left.go",  // the type
            "a.Left.go",  // a variable with the name of another type
            NONE,         // all()
            "a.Right.go", // for
            NONE,         // open()
            "a.Right.go", // resource
            NONE,         // Oops is not of the project
            "a.Right.ok", // pattern
            "a.Right.go", // pattern
            NONE,         // new Right() has no written constructor
            "a.Right.go", // var = new
            "a.Left.go",  // p
            NONE,         // var from a call
            NONE,         // run has no overload of one argument
            NONE,         // lambda parameter
            "a.Right.go", // the parameter hides the field
        ]
    );
}

#[test]
fn a_type_parameter_is_no_type_of_the_project() {
    let main = r#"package a;
class Main<T extends Left> {
  T held;
  void run(T t) { t.go(); held.go(); T.go(); }
}"#;
    let project = [
        ("a/Main.java", main),
        ("a/Left.java", "package a; class Left { void go() {} }"),
        ("a/T.java", "package a; class T { void go() {} }"),
    ];
    assert_eq!(targets(&project, "a/Main.java"), [NONE, NONE, NONE]);
}

#[test]
fn a_method_is_looked_for_up_the_chain_and_stops_outside() {
    let base = r#"package a;
class Base implements Iface {
  Base() {}
  void up() {}
  void more(int x) {}
  private void hidden() {}
  Left kept;
}"#;
    let main = r#"package a;
import static b.Util.helper;
class Main extends Base {
  void more() {}
  void run() {
    up();
    this.up();
    super.up();
    deflt();
    kept.go();
    more(1);
    more();
    hidden();
    helper();
    toString();
    new Base();
    new Main();
  }
  class Inside extends out.Lost {
    void run() { up(); Main.this.up(); own(); }
    void own() {}
  }
}"#;
    let project = [
        ("a/Main.java", main),
        ("a/Base.java", base),
        (
            "a/Iface.java",
            "package a; interface Iface { default void deflt() {} }",
        ),
        ("a/Left.java", "package a; class Left { void go() {} }"),
        (
            "b/Util.java",
            "package b; public class Util { public static void helper() {} }",
        ),
    ];
    assert_eq!(
        targets(&project, "a/Main.java"),
        [
            "a.Base.up",
            "a.Base.up",
            "a.Base.up",
            "a.Iface.deflt",
            "a.Left.go",
            "a.Base.more",
            "a.Main.more",
            NONE,
            "b.Util.helper",
            NONE,
            "a.Base.<init>",
            NONE,
            NONE,
            "a.Base.up",
            "a.Main.Inside.own",
        ]
    );
}

#[test]
fn a_small_interface_of_the_library_has_only_its_own_methods() {
    let main = r#"package a;
import java.util.concurrent.Callable;
import odd.Closeable;
class Main {
  void work() {}
  void close() {}
  class One implements Runnable, Comparable<One> {
    void go() { work(); }
  }
  class Two implements Callable<String> {
    void go() { work(); call(); }
  }
  class Three implements Closeable {
    void go() { work(); }
  }
  class Four implements AutoCloseable {
    void go() { close(); work(); }
  }
}"#;
    assert_eq!(
        targets(&[("a/Main.java", main)], "a/Main.java"),
        [
            "a.Main.work",
            "a.Main.work",
            NONE, // call() of Callable
            NONE, // not the Closeable of the library
            NONE, // close() of AutoCloseable
            "a.Main.work",
        ]
    );
}

#[test]
fn a_call_on_an_interface_goes_to_the_interface() {
    let main = r#"package a;
class Main {
  void run(Port p, Both b) { p.send(); b.send(); }
}"#;
    let project = [
        ("a/Main.java", main),
        ("a/Port.java", "package a; interface Port { void send(); }"),
        (
            "a/Impl.java",
            "package a; class Impl implements Port { public void send() {} }",
        ),
        (
            "a/Other.java",
            "package a; interface Other { void send(); }",
        ),
        (
            "a/Both.java",
            "package a; interface Both extends Port, Other {}",
        ),
    ];
    assert_eq!(targets(&project, "a/Main.java"), ["a.Port.send", TWO]);
}
