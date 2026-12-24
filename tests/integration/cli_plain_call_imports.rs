//! 0760: a plain call follows its import, on a full and on an incremental index.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
                        [dependencies]\noutside = \"1\"\n";

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn ledgerful(root: &Path, args: &[&str]) {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
}

/// `caller -> file of the callee`, or the status of an unlinked call.
fn calls(root: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut statement = conn
        .prepare(
            "SELECT s.symbol_name || ':' || COALESCE(c.symbol_name, e.unresolved_callee) \
                    || ' -> ' || COALESCE(t.file_path, e.resolution_status) \
             FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             LEFT JOIN project_symbols c ON c.id = e.callee_symbol_id \
             LEFT JOIN project_files t ON t.id = e.callee_file_id \
             WHERE e.call_kind IN ('DIRECT', 'DYNAMIC') ORDER BY 1",
        )
        .unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
#[allow(non_snake_case)]
fn a_plain_call_follows_its_import__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    // The synthetic home of the child processes lives inside the repository.
    write(root, ".git/info/exclude", "home/\n");
    write(root, "Cargo.toml", MANIFEST);
    write(
        root,
        "src/lib.rs",
        "pub mod a;\npub mod b;\npub mod facade;\npub mod run;\npub mod value;\n",
    );
    write(root, "src/a.rs", "pub fn load() {}\npub fn save() {}\n");
    write(root, "src/b.rs", "pub fn load() {}\npub fn fetch() {}\n");
    write(
        root,
        "src/facade/mod.rs",
        "mod inner;\npub use inner::fetch;\n",
    );
    write(root, "src/facade/inner.rs", "pub fn fetch() {}\n");
    write(
        root,
        "src/run.rs",
        "use crate::a::load;\nuse crate::b::load as load_b;\nuse crate::facade::fetch;\n\
         use outside::save;\n\n\
         pub fn run() {\n    load();\n    load_b();\n    fetch();\n    save();\n}\n",
    );
    write(
        root,
        "tests/t.rs",
        "use demo::a::load;\n\n#[test]\nfn t() {\n    load();\n}\n",
    );
    write(
        root,
        "src/value.rs",
        "use crate::a::load;\n\npub fn taken(load: fn()) {\n    load()\n}\n",
    );
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);
    assert_eq!(
        calls(root),
        [
            "run:fetch -> src/facade/inner.rs",
            // `load_b` is the `load` of `b`.
            "run:load -> src/a.rs",
            "run:load -> src/b.rs",
            "run:save -> UNRESOLVED",
            // `t:` sorts before `taken:`.
            "t:load -> src/a.rs",
            // A parameter of the name is not the import.
            "taken:load -> UNRESOLVED",
        ]
    );

    // A changed import, and a function that moves.
    write(
        root,
        "src/run.rs",
        "use crate::b::load;\nuse crate::facade::fetch;\n\n\
         pub fn run() {\n    load();\n    fetch();\n}\n",
    );
    write(
        root,
        "src/facade/mod.rs",
        "mod moved;\npub use moved::fetch;\n",
    );
    fs::remove_file(root.join("src/facade/inner.rs")).unwrap();
    write(root, "src/facade/moved.rs", "pub fn fetch() {}\n");
    ledgerful(root, &["index", "--incremental"]);
    assert_eq!(
        calls(root),
        [
            "run:fetch -> src/facade/moved.rs",
            "run:load -> src/b.rs",
            // `t:` sorts before `taken:`.
            "t:load -> src/a.rs",
            // A parameter of the name is not the import.
            "taken:load -> UNRESOLVED",
        ]
    );
}
