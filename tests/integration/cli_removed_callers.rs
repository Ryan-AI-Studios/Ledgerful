//! 0767: calls that still name a removed function are listed, whether the index
//! is from before or after the edit.

use crate::common::{
    git_add_and_commit, git_cmd, nested_repo_root, run_cli_isolated, setup_git_repo,
};
use serde_json::Value;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

const BEFORE: &[(&str, &str)] = &[
    ("Cargo.toml", MANIFEST),
    (
        "src/lib.rs",
        "pub mod a;\npub mod b;\npub mod gone_file;\npub mod twin;\npub mod user;\n",
    ),
    (
        "src/a.rs",
        "pub struct Bag;\n\nimpl Bag {\n    pub fn len(&self) -> usize {\n        0\n    }\n}\n\n\
         pub fn helper() {}\n\npub fn stays() {}\n\npub fn travels() -> u8 {\n    1\n}\n\n\
         fn lost() {}\n\nfn drops() {\n    lost();\n}\n",
    ),
    ("src/b.rs", "pub fn kept_b() {}\n"),
    ("src/gone_file.rs", "pub fn whole() {}\n"),
    (
        "src/twin.rs",
        "pub fn helper() {}\n\npub fn own() {\n    helper();\n}\n",
    ),
    (
        "src/user.rs",
        "pub fn run() {\n    crate::a::helper();\n    crate::a::stays();\n}\n\n\
         pub fn go() {\n    crate::gone_file::whole();\n}\n\n\
         pub fn measure(items: &[u8]) -> usize {\n    items.len()\n}\n\n\
         pub fn trip() {\n    crate::a::travels();\n}\n\n\
         pub fn other() {\n    crate::b::kept_b();\n}\n",
    ),
    (
        "app/a.py",
        "def helper():\n    pass\n\n\ndef stays():\n    pass\n",
    ),
    (
        "app/user.py",
        "from app.a import helper\n\n\ndef py_run():\n    helper()\n",
    ),
    (
        "web/a.ts",
        "export function helper() {}\n\nexport function stays() {}\n",
    ),
    (
        "web/user.ts",
        "import { helper } from './a';\n\nexport function tsRun() {\n  helper();\n}\n",
    ),
];

/// `helper`, `Bag.len`, `lost` and its caller go, `travels` moves, `b.rs` is
/// renamed and `gone_file.rs` is deleted.
fn edit(root: &Path) {
    write(
        root,
        "src/lib.rs",
        "pub mod a;\npub mod c;\npub mod far;\npub mod twin;\npub mod user;\n",
    );
    write(root, "src/a.rs", "pub struct Bag;\n\npub fn stays() {}\n");
    write(root, "src/far.rs", "pub fn travels() -> u8 {\n    1\n}\n");
    git_cmd(root, &["mv", "src/b.rs", "src/c.rs"]);
    fs::remove_file(root.join("src/gone_file.rs")).unwrap();
    write(root, "app/a.py", "def stays():\n    pass\n");
    write(root, "web/a.ts", "export function stays() {}\n");
    // So that the new file counts and the rename is seen.
    git_cmd(root, &["add", "-A", "--", "src", "app", "web"]);
}

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn start(root: &Path) {
    setup_git_repo(root);
    // The synthetic home of the child processes lives inside the repository.
    write(root, ".git/info/exclude", "home/\n");
    for (path, content) in BEFORE {
        write(root, path, content);
    }
    git_add_and_commit(root, "first");
}

fn ledgerful(root: &Path, args: &[&str]) -> String {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    stdout
}

fn json(root: &Path, args: &[&str]) -> Value {
    serde_json::from_str(ledgerful(root, args).trim()).unwrap()
}

/// `caller -> removed function`, sorted.
fn removed_calls(packet: &Value) -> Vec<String> {
    let mut calls: Vec<String> = packet["blastRadius"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| {
            edge["evidence"]
                .as_str()
                .is_some_and(|e| e.starts_with("target_removed:"))
        })
        .map(|edge| {
            assert_ne!(edge["resolutionStatus"], "RESOLVED", "{edge}");
            assert_eq!(edge["hop"], 1, "{edge}");
            format!(
                "{} -> {}",
                edge["fromSymbol"].as_str().unwrap(),
                edge["toSymbol"].as_str().unwrap()
            )
        })
        .collect();
    calls.sort();
    calls
}

const EXPECTED: [&str; 4] = [
    "go -> whole",
    "py_run -> helper",
    "run -> helper",
    "tsRun -> helper",
];

fn check_scan(root: &Path, expected: &[&str]) {
    let packet = json(root, &["scan", "--impact", "--json"]);
    assert_eq!(removed_calls(&packet), expected, "{packet}");
    // `travels` moved: its caller is listed with every index.
    let edges = packet["blastRadius"]["edges"].as_array().unwrap();
    let trips = edges
        .iter()
        .filter(|e| e["fromSymbol"] == "trip" && e["toSymbol"] == "travels")
        .count();
    assert_eq!(trips, 1, "{packet}");
    let files = packet["blastRadius"]["mustTouchFiles"].to_string();
    for file in ["src/user.rs", "app/user.py", "web/user.ts"] {
        assert!(files.contains(file), "{file}: {packet}");
    }
    assert!(!files.contains("src/gone_file.rs"), "{packet}");
    let reasons = packet["riskReasons"].to_string();
    assert!(reasons.contains("Public symbol removed: whole"), "{packet}");
}

#[test]
#[allow(non_snake_case)]
fn callers_of_removed_functions_with_an_old_and_a_new_index__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    start(root);
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);
    edit(root);

    check_scan(root, &EXPECTED);
    ledgerful(root, &["index", "--incremental"]);
    // `trip` still names the old place of `travels`. The older index had that
    // call bound, so there it is an ordinary caller of the new function.
    let mut newer = EXPECTED.to_vec();
    newer.push("trip -> travels");
    newer.sort_unstable();
    check_scan(root, &newer);
}

#[test]
#[allow(non_snake_case)]
fn change_context_lists_callers_of_committed_removals__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    start(root);
    edit(root);
    git_add_and_commit(root, "remove");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);

    let context = json(root, &["change-context", "--json", "--base-ref", "HEAD~1"]);
    let sample = context["agentSummary"]["mustTouchSample"].to_string();
    for file in ["src/user.rs", "app/user.py", "web/user.ts"] {
        assert!(sample.contains(file), "{file}: {context}");
    }
    let notes = context["blast"]["honestyNotes"].to_string();
    assert!(notes.contains("removed function"), "{context}");
}

#[test]
#[allow(non_snake_case)]
fn an_updated_caller_is_not_listed_with_an_old_index__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    write(root, ".git/info/exclude", "home/\n");
    write(root, "Cargo.toml", MANIFEST);
    write(
        root,
        "src/lib.rs",
        "pub mod a;\npub mod b;\npub mod user;\n",
    );
    write(
        root,
        "src/a.rs",
        "pub fn helper() {}\n\npub fn stays() {}\n",
    );
    write(
        root,
        "src/user.rs",
        "pub fn forgot() {\n    crate::a::helper();\n}\n\n\
         pub fn updated() {\n    crate::a::helper();\n}\n",
    );
    write(
        root,
        "src/b.rs",
        "use crate::a::helper as old;\n\npub fn elsewhere() {\n    old();\n}\n",
    );
    git_add_and_commit(root, "first");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);

    write(root, "src/a.rs", "pub fn stays() {}\n");
    write(
        root,
        "src/user.rs",
        "pub fn forgot() {\n    crate::a::helper();\n}\n\n\
         pub fn updated() {\n    crate::a::stays();\n}\n",
    );
    write(
        root,
        "src/b.rs",
        "pub fn elsewhere() {\n    crate::a::stays();\n}\n",
    );

    let packet = json(root, &["scan", "--impact", "--json"]);
    assert_eq!(removed_calls(&packet), ["forgot -> helper"], "{packet}");
}

#[test]
#[allow(non_snake_case)]
fn the_old_path_of_a_moved_function_or_namesake_is_listed__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    write(root, ".git/info/exclude", "home/\n");
    write(root, "Cargo.toml", MANIFEST);
    write(root, "src/lib.rs", "pub mod a;\npub mod user;\n");
    write(
        root,
        "src/a.rs",
        "pub fn helper() {}\n\npub fn travels() -> u8 {\n    1\n}\n",
    );
    write(
        root,
        "src/user.rs",
        "pub fn old_helper() {\n    crate::a::helper();\n}\n\n\
         pub fn new_helper() {\n    crate::a::helper();\n}\n\n\
         pub fn old_travel() {\n    crate::a::travels();\n}\n\n\
         pub fn new_travel() {\n    crate::a::travels();\n}\n",
    );
    git_add_and_commit(root, "first");

    write(
        root,
        "src/lib.rs",
        "pub mod a;\npub mod far;\npub mod user;\n",
    );
    write(root, "src/a.rs", "");
    write(
        root,
        "src/far.rs",
        "pub fn helper() -> u8 {\n    2\n}\n\npub fn travels() -> u8 {\n    1\n}\n",
    );
    write(
        root,
        "src/user.rs",
        "pub fn old_helper() {\n    crate::a::helper();\n}\n\n\
         pub fn new_helper() {\n    crate::far::helper();\n}\n\n\
         pub fn old_travel() {\n    crate::a::travels();\n}\n\n\
         pub fn new_travel() {\n    crate::far::travels();\n}\n",
    );
    git_cmd(root, &["add", "-A", "--", "src"]);
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);

    let packet = json(root, &["scan", "--impact", "--json"]);
    assert_eq!(
        removed_calls(&packet),
        ["old_helper -> helper", "old_travel -> travels"],
        "{packet}"
    );
}

#[test]
#[allow(non_snake_case)]
fn an_older_index_lists_only_the_calls_it_bound_to_the_method__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    write(root, ".git/info/exclude", "home/\n");
    write(root, "Cargo.toml", MANIFEST);
    write(root, "src/lib.rs", "pub mod a;\npub mod b;\n");
    write(
        root,
        "src/a.rs",
        "pub struct T;\n\nimpl T {\n    pub fn settle(&self, _a: u8, _b: u8) {}\n}\n",
    );
    // One argument: not a call of `T::settle`, so the index leaves it unbound.
    write(
        root,
        "src/b.rs",
        "pub fn real(t: &crate::a::T) {\n    t.settle(1, 2);\n}\n\n\
         pub fn foreign(o: outside::Thing) {\n    o.settle(1);\n}\n",
    );
    git_add_and_commit(root, "first");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);

    write(root, "src/a.rs", "pub struct T;\n");

    let packet = json(root, &["scan", "--impact", "--json"]);
    assert_eq!(removed_calls(&packet), ["real -> settle"], "{packet}");
}

#[test]
#[allow(non_snake_case)]
fn a_file_that_gives_out_a_moved_function_keeps_its_callers_whole__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    write(root, ".git/info/exclude", "home/\n");
    write(root, "Cargo.toml", MANIFEST);
    write(
        root,
        "src/lib.rs",
        "pub mod one;\npub mod two;\npub mod user;\n",
    );
    write(root, "src/one.rs", "pub fn first() {}\n");
    write(root, "src/two.rs", "pub fn second() {}\n");
    write(
        root,
        "src/user.rs",
        "pub fn run() {\n    crate::one::first();\n    crate::two::second();\n}\n",
    );
    git_add_and_commit(root, "first");

    write(
        root,
        "src/lib.rs",
        "pub mod far;\npub mod one;\npub mod two;\npub mod user;\n",
    );
    write(
        root,
        "src/far.rs",
        "pub fn first() {}\n\npub fn second() {}\n",
    );
    write(root, "src/one.rs", "pub use crate::far::*;\n");
    write(
        root,
        "src/two.rs",
        "#[cfg(test)]\nmod tests {\n    use super::*;\n}\n",
    );
    git_cmd(root, &["add", "-A", "--", "src"]);
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);

    let packet = json(root, &["scan", "--impact", "--json"]);
    assert_eq!(removed_calls(&packet), ["run -> second"], "{packet}");
}

#[test]
#[allow(non_snake_case)]
fn a_function_that_its_file_now_imports_has_no_broken_callers__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    write(root, ".git/info/exclude", "home/\n");
    write(root, "Cargo.toml", MANIFEST);
    write(
        root,
        "src/lib.rs",
        "pub mod a;\npub mod b;\npub mod user;\n",
    );
    write(root, "src/a.rs", "pub fn helper() {}\n\npub fn lost() {}\n");
    write(root, "src/b.rs", "pub fn helper() {}\n");
    write(
        root,
        "src/user.rs",
        "pub fn run() {\n    crate::a::helper();\n}\n\npub fn go() {\n    crate::a::lost();\n}\n",
    );
    git_add_and_commit(root, "first");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);
    write(root, "src/a.rs", "pub use crate::b::helper;\n");

    let packet = json(root, &["scan", "--impact", "--json"]);
    assert_eq!(removed_calls(&packet), ["go -> lost"], "{packet}");
}

#[test]
#[allow(non_snake_case)]
fn a_private_import_of_a_moved_function_hides_no_outside_caller__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    write(root, ".git/info/exclude", "home/\n");
    write(root, "Cargo.toml", MANIFEST);
    write(root, "src/lib.rs", "pub mod a;\npub mod user;\n");
    let calls = "pub fn inside() {\n    helper();\n}\n";
    write(
        root,
        "src/a.rs",
        &format!("pub mod child;\n\npub fn helper() {{}}\n\n{calls}"),
    );
    write(
        root,
        "src/a/child.rs",
        "pub fn below() {\n    super::helper();\n}\n",
    );
    write(
        root,
        "src/user.rs",
        "pub fn run() {\n    crate::a::helper();\n}\n",
    );
    git_add_and_commit(root, "first");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);

    write(
        root,
        "src/lib.rs",
        "pub mod a;\npub mod b;\npub mod user;\n",
    );
    write(
        root,
        "src/a.rs",
        &format!("pub mod child;\n\nuse crate::b::helper;\n\n{calls}"),
    );
    write(root, "src/b.rs", "pub fn helper() {}\n");
    git_cmd(root, &["add", "-A", "--", "src"]);

    // The old index, then the new one.
    for update in [false, true] {
        if update {
            ledgerful(root, &["index", "--incremental"]);
        }
        let packet = json(root, &["scan", "--impact", "--json"]);
        let listed = packet["blastRadius"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|edge| edge["fromSymbol"] == "run" && edge["toSymbol"] == "helper");
        assert!(listed, "{update}: {packet}");
        for call in removed_calls(&packet) {
            assert_eq!(call, "run -> helper", "{update}: {packet}");
        }
    }
}

/// 0784: of two methods with one name in a file, only the one that still makes
/// the call is told.
#[test]
#[allow(non_snake_case)]
fn a_caller_is_told_from_its_namesake_in_the_same_file__slow() {
    let users = |a: &str, b: &str| {
        format!(
            "pub struct A;\npub struct B;\n\n\
             impl A {{\n    pub fn run(&self) {{\n        {a}\n    }}\n}}\n\n\
             impl B {{\n    pub fn run(&self) {{\n        {b}\n    }}\n}}\n"
        )
    };
    const CALL: &str = "crate::a::helper();";
    for (a, b) in [("", CALL), (CALL, "")] {
        let tmp = tempdir().unwrap();
        let root = nested_repo_root(tmp.path());
        start(&root);
        write(&root, "src/user.rs", &users(CALL, CALL));
        write(&root, "src/twin.rs", "pub fn own() {}\n");
        for path in ["app/user.py", "web/user.ts"] {
            fs::remove_file(root.join(path)).unwrap();
        }
        git_add_and_commit(&root, "two namesakes");
        ledgerful(&root, &["init"]);
        ledgerful(&root, &["index", "--analyze-graph"]);
        write(&root, "src/a.rs", "pub fn stays() {}\n");
        write(&root, "src/user.rs", &users(a, b));
        let packet = json(&root, &["scan", "--impact", "--json"]);
        let calls: Vec<String> = removed_calls(&packet)
            .into_iter()
            .filter(|call| call.ends_with("helper"))
            .collect();
        assert_eq!(calls, ["run -> helper"], "{packet}");
    }
}

/// 0784: SCIP gives a call outside every function to the type around it.
#[test]
#[allow(non_snake_case)]
fn a_type_that_makes_the_call_is_still_told__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    start(&root);
    let user =
        "pub struct Limits;\n\nimpl Limits {\n    pub const N: () = crate::a::helper();\n}\n";
    write(&root, "src/user.rs", user);
    git_add_and_commit(&root, "a constant");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);
    let added = rusqlite::Connection::open(root.join(".ledgerful/state/ledger.db"))
        .unwrap()
        .execute(
            "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, \
             callee_file_id, call_kind, resolution_status, confidence, evidence) \
             SELECT s.id, s.file_id, t.id, t.file_id, 'DIRECT', 'RESOLVED', 1.0, 'scip:helper' \
             FROM project_symbols s, project_symbols t \
             JOIN project_files f ON f.id = t.file_id \
             WHERE s.id = (SELECT MAX(id) FROM project_symbols WHERE qualified_name = 'Limits') \
             AND t.symbol_name = 'helper' AND f.file_path = 'src/a.rs'",
            [],
        )
        .unwrap();
    assert_eq!(added, 1);
    write(&root, "src/a.rs", "pub fn stays() {}\n");
    write(
        &root,
        "src/user.rs",
        &format!("{user}\npub fn more() {{}}\n"),
    );
    let packet = json(&root, &["scan", "--impact", "--json"]);
    let calls = removed_calls(&packet);
    assert!(calls.contains(&"Limits -> helper".to_string()), "{packet}");
}
