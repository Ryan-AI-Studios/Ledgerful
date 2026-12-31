use super::super::{
    FileBindings, ImportIndex, Imports, Reach, ResolveInput, RustFacts, build_resolve_maps,
    file_facts, resolve_callee, resolve_candidate_from_row,
};
use crate::index::bindings::bindings_to_map;
use crate::index::call_graph::{CallEdge, CallKind, ResolutionStatus};
use crate::index::languages::cpp::extract_symbols;
use crate::index::references::extract_file_bindings;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// What the plain call `name()` of `caller` gives in a project of
/// `(path, text)`: the path of the target, or `AMBIGUOUS` or `UNRESOLVED`.
fn call(project: &[(&str, &str)], caller: &str, name: &str) -> String {
    call_as(project, caller, name, CallKind::Direct, None)
}

/// As [`call`], with the kind of the call and what it names before `name`.
fn call_as(
    project: &[(&str, &str)],
    caller: &str,
    name: &str,
    call_kind: CallKind,
    owner: Option<&str>,
) -> String {
    let mut candidates = Vec::new();
    let mut rows: Vec<(i64, i64, String, String)> = Vec::new();
    let mut targets: HashMap<i64, String> = HashMap::new();
    let mut bindings = FileBindings::new();
    let mut next = 0;
    for (file_id, (path, text)) in project.iter().enumerate() {
        let file_id = file_id as i64;
        // As the index keeps them: the last row of a name and kind wins.
        let mut stored = BTreeMap::new();
        for symbol in extract_symbols(text).unwrap().unwrap() {
            let qualified = symbol
                .qualified_name
                .clone()
                .unwrap_or_else(|| symbol.name.clone());
            stored.insert((qualified, symbol.kind.as_str().to_string()), symbol);
        }
        for ((qualified, kind), symbol) in stored {
            next += 1;
            targets.insert(next, (*path).to_string());
            let metadata = serde_json::to_string(&symbol.metadata).unwrap();
            rows.push((next, file_id, symbol.name.clone(), metadata));
            candidates.push(resolve_candidate_from_row(
                next,
                file_id,
                symbol.name,
                qualified,
                kind,
            ));
        }
        if let Some(found) = extract_file_bindings(Path::new(path), text).unwrap() {
            bindings.insert(file_id, bindings_to_map(&found));
        }
    }
    let ids: Vec<(i64, &str)> = project
        .iter()
        .enumerate()
        .map(|(id, file)| (id as i64, file.0))
        .collect();
    let index = ImportIndex::new(Path::new("no-such-repository"), ids.iter().copied());
    let facts = RustFacts::new(
        &index,
        rows.iter()
            .map(|(id, file, name, m)| (*id, *file, name.as_str(), Some(m.as_str()))),
    );
    let files = file_facts(ids.iter().copied());
    let (by_bare, by_qualified) = build_resolve_maps(candidates);
    let caller_file_id = project.iter().position(|f| f.0 == caller).unwrap() as i64;
    let edge = CallEdge {
        caller_name: "caller".to_string(),
        caller_file: PathBuf::from(caller),
        callee_name: name.to_string(),
        callee_file: None,
        call_kind,
        resolution_status: ResolutionStatus::Unresolved,
        confidence: 1.0,
        evidence: String::new(),
        self_type: owner.map(str::to_string),
        args: None,
        at: None,
    };
    let around = Default::default();
    let empty = HashMap::new();
    let modules = HashMap::new();
    let result = resolve_callee(ResolveInput {
        callee_name: name,
        caller_file_id,
        candidates_by_bare_name: &by_bare,
        candidates_by_qualified: &by_qualified,
        caller_module_path: None,
        caller_bindings: bindings.get(&caller_file_id).unwrap_or(&empty),
        module_path_by_file: &modules,
        rust_method_call: None,
        files: &files,
        imports: Some(Imports {
            index: &index,
            bindings: &bindings,
        }),
        reach: Some(Reach::of(&facts, &edge, &around)),
    });
    match result.callee_symbol_id {
        Some(id) => targets[&id].clone(),
        None => result.status.as_str().to_string(),
    }
}

const DEFINITION: (&str, &str) = ("add.c", "int add(int a) { return a; }\n");
const DECLARATION: (&str, &str) = ("add.h", "int add(int a);\n");
const CALLER: (&str, &str) = ("run.c", "int run(void) { return add(1); }\n");

#[test]
fn a_definition_is_meant_and_not_its_declaration() {
    let project = [DECLARATION, DEFINITION, CALLER];
    assert_eq!(call(&project, "run.c", "add"), "add.c");
    // Also when the calling file declares it itself.
    let own = ("own.c", "int add(int);\nint run(void) { return add(1); }\n");
    assert_eq!(call(&[DEFINITION, own], "own.c", "add"), "add.c");
}

#[test]
fn declarations_alone_are_taken_as_before() {
    assert_eq!(call(&[DECLARATION, CALLER], "run.c", "add"), "add.h");
    let other = ("other.h", "int add(int a);\n");
    assert_eq!(
        call(&[DECLARATION, other, CALLER], "run.c", "add"),
        "AMBIGUOUS"
    );
}

#[test]
fn a_declaration_gives_way_only_to_its_own_definition() {
    // `close` of a library that is not in the project, and a method.
    let library = ("lib.h", "int close(int handle);\n");
    let class = ("conn.hpp", "class Conn {\npublic:\n  void close() {}\n};\n");
    let caller = ("run.cpp", "int run() { return close(1); }\n");
    assert_eq!(
        call(&[library, class, caller], "run.cpp", "close"),
        "AMBIGUOUS"
    );
    let base = (
        "base.hpp",
        "class Base {\npublic:\n  virtual void close() = 0;\n};\n",
    );
    assert_eq!(
        call(&[base, class, caller], "run.cpp", "close"),
        "AMBIGUOUS"
    );
    // Control: declared in a namespace, and defined as `ns::close`.
    let header = ("ns.hpp", "namespace ns {\nint close(int handle);\n}\n");
    let source = ("ns.cpp", "int ns::close(int handle) { return handle; }\n");
    assert_eq!(
        call(&[header, source, caller], "run.cpp", "close"),
        "ns.cpp"
    );
}

#[test]
fn a_function_of_another_namespace_is_no_definition() {
    let library = ("device.h", "int close(int handle);\n");
    let own = (
        "io.cpp",
        "namespace io {\nint close(int handle) { return handle; }\n}\n",
    );
    let caller = ("run.cpp", "int run() { return close(1); }\n");
    let project = [library, own, caller];
    assert_eq!(call(&project, "run.cpp", "close"), "AMBIGUOUS");
    // `::close()` is the one outside every namespace, also in `io.cpp`.
    let global = call_as(&project, "io.cpp", "close", CallKind::Direct, Some(""));
    assert_eq!(global, "device.h");
    let named = call_as(&project, "run.cpp", "close", CallKind::Direct, Some("io"));
    assert_eq!(named, "io.cpp");
    // Also when the library header has a place that the parser cannot read.
    let unread = (
        "device.h",
        "int broken(void) {\n#if X\n  if (b) {\n#else\n  if (c) {\n#endif\n  }\n  return 1;\n}\n\
         int close(int handle);\n",
    );
    assert_ne!(call(&[unread, own, caller], "run.cpp", "close"), "io.cpp");
    // Control: its own declaration gives way.
    let header = ("io.hpp", "namespace io {\nint close(int handle);\n}\n");
    assert_eq!(call(&[header, own, caller], "run.cpp", "close"), "io.cpp");
}

#[test]
fn a_method_defined_after_using_a_namespace_is_the_target() {
    let header = (
        "w.hpp",
        "namespace ns {\nclass Widget {\npublic:\n  int value();\n};\n}\n",
    );
    let source = (
        "w.cpp",
        "using namespace ns;\nint Widget::value() { return 1; }\n",
    );
    let caller = ("run.cpp", "int run() { return 0; }\n");
    assert_eq!(call(&[header, source, caller], "run.cpp", "value"), "w.cpp");
    // The definition belongs to the class outside the namespace when there is one.
    let other = ("other.hpp", "class Widget {\npublic:\n  int value();\n};\n");
    assert_eq!(
        call(&[header, other, source, caller], "run.cpp", "value"),
        "AMBIGUOUS"
    );
}

#[test]
fn a_method_written_in_its_class_defines_no_other_class() {
    let declared = (
        "a.hpp",
        "namespace ns {\nclass Widget {\npublic:\n  static int run();\n};\n}\n",
    );
    let caller = ("use.cpp", "int f() { return ns::Widget::run(); }\n");
    let owner = Some("ns.Widget");
    for inline in [
        "class Widget {\npublic:\n  static int run() { return 0; }\n};\n",
        "namespace other {\nclass Widget {\npublic:\n  static int run() { return 0; }\n};\n}\n",
    ] {
        let project = [declared, ("b.hpp", inline), caller];
        let found = call_as(&project, "use.cpp", "run", CallKind::Direct, owner);
        assert_eq!(found, "a.hpp", "{inline}");
    }
    // Control: a definition outside the class is that of `ns::Widget`.
    let source = (
        "a.cpp",
        "using namespace ns;\nint Widget::run() { return 1; }\n",
    );
    let project = [declared, source, caller];
    let found = call_as(&project, "use.cpp", "run", CallKind::Direct, owner);
    assert_eq!(found, "a.cpp");
}

#[test]
fn a_definition_whose_namespace_is_not_known_fits_one_declaration() {
    let header = ("s.h", "namespace snap {\nint pack(int a);\n}\n");
    // The two branches of the `#if` open two braces, and one closes.
    let source = (
        "s.cc",
        "namespace snap {\nint one() {\n#if X\n  if (b) {\n#else\n  if (c) {\n#endif\n  }\n  \
         return 1;\n}\n}\nint pack(int a) { return a; }\n",
    );
    let caller = ("run.cpp", "int run() { return snap::pack(1); }\n");
    let project = [header, source, caller];
    let packed = |project: &[(&str, &str)]| {
        call_as(project, "run.cpp", "pack", CallKind::Direct, Some("snap"))
    };
    assert_eq!(packed(&project), "s.cc");
    // A method of the name is no other fit.
    let method = (
        "m.h",
        "namespace snap {\nclass Box {\npublic:\n  int pack(int a);\n};\n}\n",
    );
    assert_eq!(packed(&[header, method, source, caller]), "s.cc");
    // Two fit: nothing says which one it defines, and the call names `snap`.
    let other = ("z.h", "namespace zip {\nint pack(int a);\n}\n");
    assert_eq!(packed(&[header, other, source, caller]), "s.h");
}

#[test]
fn template_arguments_are_no_part_of_the_name() {
    let list = (
        "list.hpp",
        "namespace ns {\ntemplate <class K>\nclass List {\npublic:\n  class Iterator {\n  public:\n    \
         int Valid();\n  };\n};\ntemplate <class K>\nint List<K>::Iterator::Valid() { return 1; }\n}\n",
    );
    let caller = ("run.cpp", "int run() { return 0; }\n");
    let valid = call_as(
        &[list, caller],
        "run.cpp",
        "Valid",
        CallKind::MethodCall,
        None,
    );
    assert_eq!(valid, "list.hpp");
}

#[test]
fn two_definitions_stay_ambiguous() {
    let second = ("add_win.c", "int add(int a) { return a; }\n");
    assert_eq!(
        call(&[DECLARATION, DEFINITION, second, CALLER], "run.c", "add"),
        "AMBIGUOUS"
    );
}

#[test]
fn an_internal_function_of_another_file_is_no_target() {
    let one = ("one.c", "static int help(void) { return 1; }\n");
    let two = (
        "two.c",
        "static int help(void);\nint b(void) { return help(); }\nstatic int help(void) { return 2; }\n",
    );
    let third = ("three.c", "int c(void) { return help(); }\n");
    assert_eq!(call(&[one, third], "three.c", "help"), "UNRESOLVED");
    assert_eq!(call(&[one, two, third], "two.c", "help"), "two.c");
    let hidden = ("anon.cpp", "namespace {\nint help() { return 1; }\n}\n");
    assert_eq!(call(&[hidden, third], "three.c", "help"), "UNRESOLVED");
    // Control: external linkage.
    let open = ("open.c", "int help(void) { return 1; }\n");
    assert_eq!(call(&[open, third], "three.c", "help"), "open.c");
    assert_eq!(call(&[one, open, third], "three.c", "help"), "open.c");
}

#[test]
fn a_header_and_an_included_source_share_their_internal_functions() {
    let header = ("help.h", "static inline int help(void) { return 1; }\n");
    let caller = ("run.c", "int c(void) { return help(); }\n");
    assert_eq!(call(&[header, caller], "run.c", "help"), "help.h");
    let source = ("src/impl.c", "static int inner(void) { return 3; }\n");
    for include in ["../src/impl.c", "impl.c"] {
        let text = format!("#include \"{include}\"\nint outer(void) {{ return inner(); }}\n");
        let unity = ("test/unity.c", text.as_str());
        assert_eq!(
            call(&[source, unity], "test/unity.c", "inner"),
            "src/impl.c"
        );
    }
    let apart = ("test/apart.c", "int outer(void) { return inner(); }\n");
    assert_eq!(
        call(&[source, apart], "test/apart.c", "inner"),
        "UNRESOLVED"
    );
}

#[test]
fn a_method_name_of_the_standard_library_is_not_enough() {
    let list = (
        "list.hpp",
        "class List {\npublic:\n  void push_back(int a) {}\n  void Append(int a) {}\n};\n",
    );
    let caller = ("run.cpp", "int main() { return 0; }\n");
    let project = [list, caller];
    let method = |name, owner| call_as(&project, "run.cpp", name, CallKind::MethodCall, owner);
    assert_eq!(method("push_back", None), "AMBIGUOUS");
    // Controls: a name of the project alone, and a call on the object itself.
    assert_eq!(method("Append", None), "list.hpp");
    assert_eq!(method("push_back", Some("this")), "list.hpp");
}

#[test]
fn a_call_on_another_object_does_not_prefer_its_own_file() {
    let lru = (
        "lru.hpp",
        "class Lru {\npublic:\n  int Insert(int a) { return a; }\n};\n",
    );
    let outer = (
        "outer.cpp",
        "class Outer {\npublic:\n  int Insert(int a) { return cache_->Insert(a); }\n};\n",
    );
    let insert = |project: &[(&str, &str)], owner| {
        call_as(project, "outer.cpp", "Insert", CallKind::MethodCall, owner)
    };
    assert_eq!(insert(&[lru, outer], None), "AMBIGUOUS");
    // Controls: on the object itself, and when there is one method only.
    assert_eq!(insert(&[lru, outer], Some("this")), "outer.cpp");
    assert_eq!(insert(&[outer], None), "outer.cpp");
}

#[test]
fn the_class_that_a_call_names_is_meant() {
    let status = (
        "status.h",
        "class Status {\npublic:\n  static int Bad() { return 1; }\n};\n",
    );
    let open = (
        "open.cpp",
        "class Reporter {\npublic:\n  void Bad() {}\n};\nint move(int a) { return a; }\n",
    );
    let project = [status, open];
    let named = |name, owner| call_as(&project, "open.cpp", name, CallKind::Direct, Some(owner));
    assert_eq!(named("Bad", "Status"), "status.h");
    assert_eq!(named("Bad", "db.Status"), "status.h");
    // Control: `Other` can be an alias or a class that inherits it.
    assert_eq!(named("Bad", "Other"), "open.cpp");
    assert_eq!(named("move", "std"), "UNRESOLVED");
    assert_eq!(named("move", "std.ranges"), "UNRESOLVED");
    assert_eq!(named("move", ".std"), "UNRESOLVED");
    assert_eq!(named("move", ""), "open.cpp");
}

#[test]
fn a_method_defined_outside_its_class_is_the_target() {
    let header = (
        "w.hpp",
        "class Widget {\npublic:\n  int value();\n  static int sm();\n};\n",
    );
    let source = (
        "w.cpp",
        "int Widget::value() { return 1; }\nint Widget::sm() { return 2; }\n",
    );
    let caller = (
        "use.cpp",
        "int use(Widget& w) { return w.value() + Widget::sm(); }\n",
    );
    for name in ["value", "sm"] {
        assert_eq!(call(&[header, source, caller], "use.cpp", name), "w.cpp");
        assert_eq!(call(&[header, caller], "use.cpp", name), "w.hpp");
    }
}
