//! 0800: a `use` of one inline module reaches the helper of another inline
//! module of the same file.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

/// `help` is a function inside `run`: four lines.
const NESTED: &str = "pub fn run() {\n    fn help() {}\n    help();\n}\n";
/// `help` is a function of the file: four lines.
const TOP: &str = "pub fn help() {}\npub fn run() {\n    help();\n}\n";
/// The helper is on the third line of these.
const TEST_UTIL: &str = "#[cfg(test)]\nmod test_util {\n    pub fn help() {}\n}\n";

fn tests_with(uses: &str, call: &str) -> String {
    format!(
        "#[cfg(test)]\nmod tests {{\n    use {uses};\n    #[test]\n    fn a() {{\n        {call}();\n    }}\n}}\n"
    )
}

/// The source of each module `cNN`. `help` is written `helpNN` in it, so that
/// no case sees the functions of another.
fn cases() -> Vec<(&'static str, String)> {
    let with =
        |outside: &str, uses: &str| format!("{outside}{TEST_UTIL}{}", tests_with(uses, "help"));
    let sub = "#[cfg(test)]\nmod tests {\n    mod sub {\n        pub fn help() {}\n    }\n    \
               use self::sub::help;\n    #[test]\n    fn a() {\n        help();\n    }\n}\n";
    let more = "#[cfg(test)]\nmod more_util {\n    pub fn help() {}\n}\n";
    let elsewhere = "pub fn other() {\n    help();\n}\n#[cfg(test)]\nmod uses {\n    \
                     use super::test_util::*;\n}\n#[cfg(test)]\nmod tests {\n    #[test]\n    \
                     fn a() {\n        help();\n    }\n}\n";
    let util = "mod util {\n    pub fn help() {}\n}\n";
    let user = |uses: &str| {
        format!("mod user {{\n    use {uses};\n    fn a() {{\n        help();\n    }}\n}}\n")
    };
    let bare = "mod bare {\n    fn b() {\n        help();\n    }\n}\n";
    vec![
        ("c01", with(NESTED, "super::test_util::*")),
        ("c02", with(NESTED, "super::test_util::help")),
        ("c03", with(TOP, "super::test_util::*")),
        ("c04", with(TOP, "super::test_util::help")),
        (
            "c05",
            format!(
                "{TOP}{TEST_UTIL}{}",
                tests_with("super::test_util::help as h", "h")
            ),
        ),
        ("c06", with(TOP, "crate::c06::test_util::help")),
        ("c07", format!("{TOP}{sub}")),
        (
            "c08",
            format!(
                "{NESTED}{TEST_UTIL}{more}{}",
                tests_with("{super::test_util::*, super::more_util::*}", "help")
            ),
        ),
        ("c09", with(TOP, "{super::*, super::test_util::*}")),
        ("c10", format!("{NESTED}{TEST_UTIL}{elsewhere}")),
        (
            "c11",
            format!("{NESTED}{util}{}{bare}", user("super::util::help")),
        ),
        ("c12", with(TOP, "super::*")),
        ("c13", format!("{TOP}{util}{}", user("super::util::*"))),
        (
            "c14",
            with(TOP, "{super::*, super::test_util::*}").replace("    pub fn", "    fn"),
        ),
        (
            "c15",
            with(NESTED, "{super::test_util::*, crate::far::help}"),
        ),
        (
            "c16",
            with(TOP, "super::test_util::*").replace("    pub fn help", "    pub fn other"),
        ),
    ]
}

/// A repository of `files`, indexed; `file:caller -> callee:line` of each plain
/// call, or its status.
fn calls(files: &[(String, String)]) -> Vec<String> {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    let write = |path: &str, content: &str| {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    };
    // The synthetic home of the child processes lives inside the repository.
    write(".git/info/exclude", "home/\n");
    for (path, content) in files {
        write(path, content);
    }
    git_add_and_commit(&root, "initial");
    for args in [&["init"][..], &["index", "--analyze-graph"][..]] {
        let (stdout, stderr, code) = run_cli_isolated(&root, args);
        assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    }
    rows(&root)
}

fn rows(root: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut statement = conn
        .prepare(
            "SELECT f.file_path || ':' || s.symbol_name || ' -> ' \
                    || COALESCE(c.qualified_name || ':' || c.line_start, e.resolution_status) \
             FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             JOIN project_files f ON f.id = e.caller_file_id \
             LEFT JOIN project_symbols c ON c.id = e.callee_symbol_id \
             WHERE e.call_kind = 'DIRECT' \
             ORDER BY 1",
        )
        .unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The files of a crate with the modules of `cases`, and a namesake of every
/// helper in another file.
fn crate_of(cases: &[(&str, String)]) -> Vec<(String, String)> {
    let mut lib = String::new();
    let mut far = String::new();
    let mut files = vec![(
        "Cargo.toml".to_string(),
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n".to_string(),
    )];
    for (module, source) in cases {
        let help = module.replace('c', "help");
        lib.push_str(&format!("mod {module};\n"));
        far.push_str(&format!("pub fn {help}() {{}}\n"));
        files.push((format!("src/{module}.rs"), source.replace("help", &help)));
    }
    lib.push_str("mod far;\n");
    files.push(("src/lib.rs".to_string(), lib));
    files.push(("src/far.rs".to_string(), far));
    files
}

#[test]
#[allow(non_snake_case)]
fn a_use_of_a_sibling_module_reaches_its_helper__slow() {
    let cases = cases();
    let expected = [
        "src/c01.rs:a -> test_util::help01:7",
        "src/c01.rs:run -> run::help01:2",
        "src/c02.rs:a -> test_util::help02:7",
        "src/c02.rs:run -> run::help02:2",
        "src/c03.rs:a -> test_util::help03:7",
        "src/c03.rs:run -> help03:1",
        "src/c04.rs:a -> test_util::help04:7",
        "src/c04.rs:run -> help04:1",
        "src/c05.rs:a -> test_util::help05:7",
        "src/c05.rs:run -> help05:1",
        "src/c06.rs:a -> test_util::help06:7",
        "src/c06.rs:run -> help06:1",
        "src/c07.rs:a -> tests::sub::help07:8",
        "src/c07.rs:run -> help07:1",
        "src/c08.rs:a -> AMBIGUOUS",
        "src/c08.rs:run -> run::help08:2",
        "src/c09.rs:a -> AMBIGUOUS",
        "src/c09.rs:run -> help09:1",
        "src/c10.rs:a -> UNRESOLVED",
        "src/c10.rs:other -> UNRESOLVED",
        "src/c10.rs:run -> run::help10:2",
        "src/c11.rs:a -> help11:6",
        "src/c11.rs:b -> UNRESOLVED",
        "src/c11.rs:run -> run::help11:2",
        "src/c12.rs:a -> help12:1",
        "src/c12.rs:run -> help12:1",
        // Two modules that are no tests share one row, that of the later one.
        "src/c13.rs:a -> help13:6",
        "src/c13.rs:run -> help13:6",
        // The function of `test_util` is private.
        "src/c14.rs:a -> help14:1",
        "src/c14.rs:run -> help14:1",
        "src/c15.rs:a -> help15:15",
        "src/c15.rs:run -> run::help15:2",
        "src/c16.rs:a -> UNRESOLVED",
        "src/c16.rs:run -> help16:1",
    ];
    assert_eq!(calls(&crate_of(&cases)), expected);

    // Without a namesake in another file.
    let mut alone = crate_of(&cases[1..2]);
    alone.retain(|(path, _)| path != "src/far.rs");
    for (path, content) in &mut alone {
        if path == "src/lib.rs" {
            *content = content.replace("mod far;\n", "");
        }
    }
    assert_eq!(
        calls(&alone),
        [
            "src/c02.rs:a -> test_util::help02:7",
            "src/c02.rs:run -> run::help02:2",
        ]
    );
}
