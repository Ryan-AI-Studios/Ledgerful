//! 0782: the two callers that the risk reasons name are those a reader has to
//! look at: outside the change first, tests last.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use serde_json::Value;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

const CORE: &str = "pub fn price() -> u32 {\n    1\n}\n\n\
    pub fn b_inside() -> u32 {\n    price()\n}\n\n\
    #[cfg(test)]\nmod tests {\n    use super::*;\n\n\
    \x20   fn a_helper() -> u32 {\n        price()\n    }\n\n\
    \x20   #[test]\n    fn a_first() {\n        price();\n    }\n}\n";

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// Names of the callers told, with `users` as `src/user.rs`, after an edit of
/// `price`.
fn named(core: &str, users: &str) -> Vec<String> {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    // The synthetic home of the child processes lives inside the repository.
    write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
    write(
        &root,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(&root, "src/lib.rs", "pub mod core;\npub mod user;\n");
    write(&root, "src/core.rs", core);
    write(&root, "src/user.rs", users);
    git_add_and_commit(&root, "first");
    for args in [&["init"][..], &["index", "--analyze-graph"]] {
        let (stdout, stderr, code) = run_cli_isolated(&root, args);
        assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    }
    write(
        &root,
        "src/core.rs",
        &core.replacen("    1\n", "    2\n", 1),
    );
    let (stdout, stderr, code) = run_cli_isolated(&root, &["scan", "--impact", "--json"]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    let report: Value = serde_json::from_str(stdout.trim()).unwrap();
    report["riskReasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|reason| reason.as_str()?.strip_prefix("Structurally coupled: "))
        .map(|text| text.strip_suffix(" calls price").unwrap().to_string())
        .collect()
}

#[test]
fn callers_outside_the_change_are_named_before_tests() {
    let caller = |name: &str| format!("pub fn {name}() -> u32 {{\n    price()\n}}\n\n");
    let users = |names: &[&str]| {
        let body: String = names.iter().map(|name| caller(name)).collect();
        format!("use crate::core::price;\n\n{body}")
    };
    assert_eq!(
        named(CORE, &users(&["y_tax", "z_bill"])),
        ["y_tax", "z_bill"]
    );
    // The one outside is a stronger reason, so it comes first (0819).
    assert_eq!(named(CORE, &users(&["z_bill"])), ["z_bill", "b_inside"]);
    // A test of the same name does not make a method a test.
    let method = "use crate::core::price;\n\npub struct Cart;\n\nimpl Cart {\n    \
        pub fn d_add(&self) -> u32 {\n        price()\n    }\n}\n\n\
        #[cfg(test)]\nmod tests {\n    #[test]\n    fn d_add() {\n        \
        assert_eq!(super::Cart.d_add(), 1);\n    }\n}\n";
    let two_inside = CORE.replacen(
        "#[cfg(test)]",
        "pub fn c_inside() -> u32 {\n    price()\n}\n\n#[cfg(test)]",
        1,
    );
    assert_eq!(named(&two_inside, method), ["d_add", "b_inside"]);
    // Tests are named when nothing else calls the function.
    let only_tests = CORE.replacen("    price()\n}\n\n#", "    7\n}\n\n#", 1);
    assert_eq!(named(&only_tests, "\n"), ["a_first", "a_helper"]);
}

/// Two methods of one name in one file: only a caller of the one whose
/// signature changed makes the change high (0819).
#[test]
fn a_caller_of_a_namesake_in_the_same_file_is_no_user() {
    let core = "pub struct Open;\n\nimpl Open {\n    pub fn make() -> u32 {\n        1\n    }\n}\n\n\
        pub struct Shut;\n\nimpl Shut {\n    pub fn make() -> u32 {\n        2\n    }\n}\n";
    for (used, level) in [("Open", "high"), ("Shut", "medium")] {
        let tmp = tempdir().unwrap();
        let root = nested_repo_root(tmp.path());
        setup_git_repo(&root);
        write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
        write(
            &root,
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        write(&root, "src/lib.rs", "pub mod core;\npub mod user;\n");
        write(&root, "src/core.rs", core);
        let user =
            format!("use crate::core::{used};\n\npub fn run() -> u32 {{\n    {used}::make()\n}}\n");
        write(&root, "src/user.rs", &user);
        git_add_and_commit(&root, "first");
        for args in [&["init"][..], &["index", "--analyze-graph"]] {
            let (stdout, stderr, code) = run_cli_isolated(&root, args);
            assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
        }
        let edited = core
            .replacen(
                "make() -> u32 {\n        1",
                "make(n: u32) -> u32 {\n        n",
                1,
            )
            .replacen("        2\n", "        3\n", 1);
        write(&root, "src/core.rs", &edited);
        let (stdout, stderr, code) = run_cli_isolated(&root, &["scan", "--impact", "--json"]);
        assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
        let report: Value = serde_json::from_str(stdout.trim()).unwrap();
        assert_eq!(report["riskLevel"], level, "{used}: {report:#}");
    }
}
