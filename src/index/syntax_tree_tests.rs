//! 0795: a file that is nested too deeply is refused, not walked.

use super::*;
use crate::config::model::Config;
use crate::index::entrypoint::typescript::parse_typescript_tests;
use crate::index::entrypoint::{
    detect_python_entrypoints, detect_rust_entrypoints, detect_typescript_entrypoints,
};
use crate::index::languages::{self, Language};
use crate::index::metrics::{ComplexityScorer, NativeComplexityScorer};
use crate::index::observability::file_patterns;
use crate::index::orchestrator::ProjectIndexer;
use crate::index::references::{extract_file_bindings, extract_import_export};
use crate::semantic::chunker::AstChunker;
use crate::state::storage::StorageManager;
use camino::{Utf8Path, Utf8PathBuf};
use std::path::Path;

fn parser_of(file: &str) -> Parser {
    let path = Path::new(file);
    let language: tree_sitter::Language = match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => tree_sitter_rust::LANGUAGE.into(),
        Some("py") => tree_sitter_python::LANGUAGE.into(),
        Some("go") => tree_sitter_go::LANGUAGE.into(),
        Some("java") => tree_sitter_java::LANGUAGE.into(),
        Some("cpp") => tree_sitter_cpp::LANGUAGE.into(),
        _ => languages::typescript::select_ts_language(Some(path)),
    };
    let mut parser = Parser::new();
    parser.set_language(&language).expect("grammar");
    parser
}

/// 0804: the extractors read one file after another, so the last trees are kept.
#[test]
fn a_text_that_was_just_read_is_not_parsed_again() {
    let read = |file: &str, text: &str| {
        let tree = parse(&mut parser_of(file), text).expect("tree");
        // Each clone has a root of its own above the same nodes. The clone here
        // keeps them alive.
        (tree.root_node().child(0).expect("node").id(), tree)
    };
    let (first, _a) = read("a.rs", "fn a() {}");
    assert_eq!(read("b.rs", "fn a() {}").0, first, "same text");
    let (python, _b) = read("a.py", "fn a() {}");
    assert_ne!(python, first, "another language");
    assert_eq!(read("a.rs", "fn a() {}").0, first, "still kept");
    let (other, tree) = read("a.rs", "fn b() {}");
    assert_ne!(other, first, "another text of the same length");
    assert_eq!(tree.root_node().end_byte(), 9);
    assert_eq!(read("a.rs", "fn a() {}").0, first, "used last but one");
    let (_, _c) = read("a.rs", "fn c() {}");
    let (_, _d) = read("a.rs", "fn d() {}");
    assert_ne!(read("a.rs", "fn a() {}").0, first, "gone after two others");
    KEPT.with_borrow(|kept| assert_eq!(kept.len(), KEPT_TREES));

    let long = format!("fn a() {{}}{}", " ".repeat(MAX_KEPT_TEXT));
    let (_, _long) = read("a.rs", &long);
    KEPT.with_borrow(|kept| assert!(kept.iter().all(|p| p.text.len() < 100)));
}

/// 0804: a refused text stays refused.
#[test]
fn a_text_that_is_too_deep_is_refused_each_time() {
    let text = source("a.js", "paren", MAX_DEPTH + 10);
    let mut parser = parser_of("a.js");
    for _ in 0..2 {
        assert_eq!(parse(&mut parser, &text).err(), Some(NoTree::TooDeep));
    }
}

/// A function around `n` levels of `shape`.
fn source(file: &str, shape: &str, n: usize) -> String {
    let nested = |open: &str, inner: &str, close: &str, n: usize| {
        format!("{}{inner}{}", open.repeat(n), close.repeat(n))
    };
    let extension = file.rsplit('.').next().unwrap_or_default();
    if shape == "block" && extension != "py" {
        let block = nested("{", "", "}", n);
        return match extension {
            "rs" => format!("pub fn a() {{ {block} }}\n"),
            "go" => format!("package a\nfunc A() {{ {block} }}\n"),
            "java" => format!("class A {{ void a() {{ {block} }} }}\n"),
            "cpp" => format!("void a() {{ {block} }}\n"),
            _ => format!("function a() {{ {block} }}\n"),
        };
    }
    let value = match shape {
        "sum" => format!("1{}", "+1".repeat(n)),
        "paren" => nested("(", "1", ")", n),
        "call" => nested("f(", "1", ")", n),
        // Every walker goes to the full depth; few calls, because each looks
        // up all the nodes above it.
        "calls_outside" => {
            let calls = n.min(100);
            let inner = nested("(", "1", ")", n - calls);
            nested("f(", &inner, ")", calls)
        }
        _ => nested("[", "", "]", n),
    };
    match extension {
        "rs" => format!("pub fn a() -> u64 {{ {value} }}\n"),
        "py" => format!("def a():\n    return {value}\n"),
        "go" => format!("package a\nfunc A() int {{ return {value} }}\n"),
        "java" => format!("class A {{ int a() {{ return {value}; }} }}\n"),
        "cpp" => format!("int a() {{ return {value}; }}\n"),
        _ => format!("function a() {{ return {value}; }}\n"),
    }
}

/// The greatest `n` of `shape` that is read.
fn most_levels(file: &str, shape: &str) -> usize {
    let mut parser = parser_of(file);
    // Each level adds a node or more, so the second is refused.
    let (mut read, mut refused) = (1, MAX_DEPTH + 1);
    while refused - read > 1 {
        let middle = (read + refused) / 2;
        match parse(&mut parser, source(file, shape, middle)) {
            Ok(_) => read = middle,
            Err(_) => refused = middle,
        }
    }
    read
}

/// Every reader of source text; the errors of those that give one.
fn read_all(file: &str, content: &str) -> (usize, Vec<miette::Report>) {
    let path = Path::new(file);
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let parsed = languages::parse_symbols(path, content);
    let symbols = match &parsed {
        Ok(Some(symbols)) => symbols.as_slice(),
        _ => &[],
    };
    let found = symbols.len();
    let language = Language::from_extension(extension).expect("language");
    let scorer = NativeComplexityScorer::new();
    let mut errors: Vec<miette::Report> = [
        languages::extract_calls(path, content, symbols).err(),
        languages::extract_routes(path, content, symbols).err(),
        languages::extract_data_models(path, content, symbols).err(),
        languages::extract_logging_patterns(path, content).err(),
        languages::extract_error_handling(path, content).err(),
        languages::extract_telemetry_patterns(path, content).err(),
        file_patterns(path, content).err(),
        extract_import_export(path, content).err(),
        extract_file_bindings(path, content).err(),
        scorer
            .score_file(Utf8Path::new(file), content, language)
            .err(),
        AstChunker::chunk_file(path, content).err(),
    ]
    .into_iter()
    .flatten()
    .collect();
    languages::syntax_facts(path, content);
    match extension {
        "rs" => {
            detect_rust_entrypoints(content, symbols);
        }
        "py" => {
            detect_python_entrypoints(content, symbols, file);
        }
        "ts" | "js" => {
            detect_typescript_entrypoints(content, symbols, file);
            parse_typescript_tests(path, content);
        }
        _ => {}
    }
    errors.extend(parsed.err());
    (found, errors)
}

/// Read the deepest files that are accepted, and far deeper ones, on the stack
/// that production gives the extractors.
fn read_at_and_over_the_limit(file: &'static str) {
    let thread = std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(move || {
            for shape in ["sum", "paren", "calls_outside", "block"] {
                let n = most_levels(file, shape);
                let (found, errors) = read_all(file, &source(file, shape, n));
                assert!(errors.is_empty(), "{file} {shape} {n}: {errors:?}");
                assert!(found > 0, "{file} {shape} {n}");
            }
            assert!(most_levels(file, "sum") >= 5_000, "{file}");
            for shape in ["sum", "paren", "call", "block"] {
                let (found, errors) = read_all(file, &source(file, shape, 20_000));
                assert_eq!(found, 0, "{file} {shape}");
                assert!(!errors.is_empty(), "{file} {shape}");
                assert!(errors.iter().all(is_too_deep), "{file} {shape}: {errors:?}");
            }
        })
        .expect("spawn");
    thread.join().expect("join");
}

#[test]
fn deep_rust_is_refused() {
    read_at_and_over_the_limit("deep.rs");
}

#[test]
fn deep_typescript_is_refused() {
    read_at_and_over_the_limit("deep.ts");
}

#[test]
fn deep_javascript_is_refused() {
    read_at_and_over_the_limit("deep.js");
}

#[test]
fn deep_python_is_refused() {
    read_at_and_over_the_limit("deep.py");
}

#[test]
fn deep_go_is_refused() {
    read_at_and_over_the_limit("deep.go");
}

#[test]
fn deep_java_is_refused() {
    read_at_and_over_the_limit("Deep.java");
}

#[test]
fn deep_cpp_is_refused() {
    read_at_and_over_the_limit("deep.cpp");
}

/// The depth of the deepest node, counted another way.
fn depth_of(tree: &Tree) -> usize {
    let mut deepest = 0;
    let mut nodes = vec![(tree.root_node(), 0)];
    while let Some((node, depth)) = nodes.pop() {
        deepest = deepest.max(depth);
        let mut cursor = node.walk();
        nodes.extend(node.children(&mut cursor).map(|child| (child, depth + 1)));
    }
    deepest
}

#[test]
fn the_limit_is_the_depth_of_the_deepest_node() {
    let mut parser = parser_of("a.js");
    let small = parser.parse(source("a.js", "sum", 10), None).expect("tree");
    // One term more is one level more.
    let at_limit = 10 + MAX_DEPTH - depth_of(&small);
    for (n, depth) in [
        (at_limit - 1, MAX_DEPTH - 1),
        (at_limit, MAX_DEPTH),
        (at_limit + 1, MAX_DEPTH + 1),
    ] {
        let text = source("a.js", "sum", n);
        let tree = parser.parse(&text, None).expect("tree");
        assert_eq!(depth_of(&tree), depth);
        let refused = parse(&mut parser, &text).err();
        assert_eq!(refused, (depth > MAX_DEPTH).then_some(NoTree::TooDeep));
    }
}

#[test]
fn broken_syntax_still_gives_a_tree() {
    let mut parser = parser_of("a.rs");
    let tree = parse(&mut parser, "fn a( {{ let = ;").expect("tree");
    assert!(tree.root_node().has_error());
}

#[test]
fn an_index_reads_the_files_beside_a_deep_one() {
    let repo = tempfile::tempdir().expect("repo");
    std::fs::create_dir_all(repo.path().join("src")).expect("mkdir");
    std::fs::write(
        repo.path().join("src/deep.ts"),
        source("deep.ts", "sum", 20_000),
    )
    .expect("deep");
    std::fs::write(
        repo.path().join("src/ok.ts"),
        "function getUsers(req, res) {}\napp.get('/users', getUsers);\n",
    )
    .expect("ok");
    let state = tempfile::tempdir().expect("state");
    let root = Utf8PathBuf::from_path_buf(repo.path().to_path_buf()).expect("utf8 root");
    let storage = StorageManager::init(&state.path().join("ledger.db")).expect("storage");
    let mut indexer = ProjectIndexer::new(storage, root, Config::default());
    indexer.full_index().expect("full index");

    let of = |file: &str| -> (String, i64) {
        indexer
            .storage()
            .get_connection()
            .query_row(
                "SELECT parse_status, \
                 (SELECT COUNT(*) FROM project_symbols WHERE file_id = project_files.id) \
                 FROM project_files WHERE file_path = ?1",
                [file],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("file row")
    };
    assert_eq!(of("src/deep.ts"), ("PARSE_FAILED".to_string(), 0));
    assert_eq!(of("src/ok.ts"), ("OK".to_string(), 1));

    // The deep file does not keep the routes of the others from being written.
    let routes = indexer.extract_routes().expect("routes");
    assert_eq!(
        (routes.total_routes, routes.files_skipped, routes.partial),
        (1, 1, false)
    );
}

/// `body` in a function of the language of `file`.
fn in_function(file: &str, body: &str) -> String {
    match file.rsplit('.').next().unwrap_or_default() {
        "rs" => format!("pub fn a(x: X) {{ {body} }}\n"),
        "py" => format!("def a(x):\n    {body}\n"),
        "go" => format!("package p\nfunc a(x X) {{ {body} }}\n"),
        "java" => format!("class A {{ void a(X x) {{ {body} }} }}\n"),
        "cpp" => format!("void a(X x) {{ {body} }}\n"),
        _ => format!("function a(x) {{ {body} }}\n"),
    }
}

/// `count` calls are read from `content`, all made by `caller`.
fn assert_calls(file: &str, content: &str, count: usize, caller: &str) {
    let calls = on_deep_stack(|| languages::extract_calls(Path::new(file), content, &[]))
        .expect("spawn")
        .expect("calls");
    assert_eq!(calls.len(), count, "{file}");
    assert!(
        calls.iter().all(|call| call.caller_name == caller),
        "{file}"
    );
}

/// A long chain and a long sum of calls, each as deep as it is long. A reader
/// that looks for the nodes above a call from the root each time needs minutes.
fn read_long_expressions(file: &str, caller: &str) {
    let started = std::time::Instant::now();
    let semicolon = if file.ends_with(".py") { "" } else { ";" };
    let chain = format!("x{}{semicolon}", ".b()".repeat(3_000));
    assert_calls(file, &in_function(file, &chain), 3_000, caller);
    let terms: Vec<String> = (0..1_500).map(|i| format!("g({i}) + g({i})")).collect();
    let sum = format!("x = {}{semicolon}", terms.join(" + "));
    assert_calls(file, &in_function(file, &sum), 3_000, caller);
    assert!(started.elapsed().as_secs() < 60, "{file}");
}

#[test]
fn long_rust_expressions_are_read() {
    read_long_expressions("long.rs", "a");
}

#[test]
fn long_typescript_expressions_are_read() {
    read_long_expressions("long.ts", "a");
}

#[test]
fn long_python_expressions_are_read() {
    read_long_expressions("long.py", "a");
}

#[test]
fn long_go_expressions_are_read() {
    read_long_expressions("long.go", "a");
}

#[test]
fn long_java_expressions_are_read() {
    read_long_expressions("Long.java", "A.a");
}

#[test]
fn long_cpp_expressions_are_read() {
    read_long_expressions("long.cpp", "a");
}

#[test]
fn many_else_if_branches_are_read() {
    for (file, caller) in [
        ("long.rs", "a"),
        ("long.ts", "a"),
        ("long.go", "a"),
        ("Long.java", "A.a"),
        ("long.cpp", "a"),
    ] {
        let test = match file.rsplit('.').next() {
            Some("rs" | "go") => "g()",
            _ => "(g())",
        };
        let branch = format!("if {test} {{}}");
        let body = vec![branch; 2_500].join(" else ");
        assert_calls(file, &in_function(file, &body), 2_500, caller);
    }
    let body = format!(
        "if g():\n        pass\n{}",
        "    elif g():\n        pass\n".repeat(2_499)
    );
    assert_calls("long.py", &in_function("long.py", &body), 2_500, "a");
}

/// Every node of `tree`.
fn all_nodes(tree: &Tree) -> Vec<Node<'_>> {
    let mut all = Vec::new();
    let mut open = vec![tree.root_node()];
    while let Some(node) = open.pop() {
        all.push(node);
        let mut cursor = node.walk();
        open.extend(node.children(&mut cursor));
    }
    all
}

#[test]
fn the_surroundings_are_those_that_a_search_from_the_root_gives() {
    for (file, text) in [
        (
            "a.rs",
            "//! Doc\n#![allow(unused)]\n\n// one\n#[cfg(test)]\n/* two */\n#[derive(Debug)]\n\
             pub(crate) struct S { a: u8 }\nmod m {\n    #[inline]\n    fn f() {}\n}\n\
             impl S {\n    // three\n    fn g(&self) -> u8 { self.a + self.a + 1 }\n}\n\
             pub use a::{b, c as d};\n",
        ),
        (
            "a.py",
            "# one\nclass A:\n    @staticmethod\n    # two\n    def f(a, b=1):\n\
             \x20       return a + b\n\ndef g():\n    pass\n",
        ),
        (
            "a.go",
            "package p\n\n// one\nconst (\n\tA = 1\n\tB = 2\n)\n\ntype T struct{ a int }\n\n\
             func (t *T) F() int { return t.a }\n",
        ),
        (
            "a.ts",
            "// one\nexport class A {\n  private load = () => 1;\n  run(x: number) { return x; }\n}\n\
             export default () => [1, 2].map((x) => x);\n",
        ),
        (
            "a.js",
            "/* one */\nexports.f = function () {};\nconst g = async () => { await f(); };\n",
        ),
        (
            "A.java",
            "class A {\n    // one\n    @Override\n    public int f(int a) { return a; }\n}\n",
        ),
        (
            "a.cpp",
            "// one\nnamespace n {\nstruct S { int a; };\nint f(int a) { return a; }\n}\n",
        ),
    ] {
        let tree = parse(&mut parser_of(file), text).expect("tree");
        let root = tree.root_node();
        assert!(!root.has_error(), "{file}");
        let around = Surroundings::of(root);
        let all = all_nodes(&tree);
        assert_eq!(around.nodes.len(), all.len(), "{file}");
        for node in all {
            assert_eq!(
                around.above(node),
                nodes_above(root, node),
                "{file} {node:?}"
            );
            assert_eq!(around.parent(node), node.parent(), "{file} {node:?}");
            let previous = around.prev_sibling(node);
            assert_eq!(previous, node.prev_sibling(), "{file} {node:?}");
            let named = around.prev_named_sibling(node);
            assert_eq!(named, node.prev_named_sibling(), "{file} {node:?}");
        }
    }
}

#[test]
fn the_surroundings_of_a_deep_file_are_read_without_recursion() {
    let levels = MAX_DEPTH / 2;
    let text = source("a.js", "paren", levels);
    let tree = parse(&mut parser_of("a.js"), &text).expect("tree");
    let at = text.find('1').expect("innermost");
    let innermost = tree
        .root_node()
        .descendant_for_byte_range(at, at + 1)
        .expect("node");
    let around = Surroundings::of(tree.root_node());
    let above = around.above(innermost);
    assert!(above.len() > levels);
    assert_eq!(above.first(), Some(&tree.root_node()));
    assert_eq!(above.last().copied(), around.parent(innermost));
}
