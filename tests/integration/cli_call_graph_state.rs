//! 0715: the call graph state through the real CLI and a real commit hook.

use crate::common::{
    git_add_and_commit, git_add_and_commit_if_dirty, isolate_cli_env, run_cli_isolated,
    setup_git_repo, synthetic_home,
};
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::tempdir;

const MISSING: &str = "Callers may be missing";
const COMMAND: &str = "ledgerful index --incremental";

fn write(root: &Path, path: &str, content: &str) {
    fs::write(root.join(path), content).unwrap();
}

fn helper(step: u32) -> String {
    format!("pub fn helper() {{\n    let _step = {step};\n}}\n")
}

fn ledgerful(root: &Path, args: &[&str]) -> String {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    stdout
}

fn database(root: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db")).unwrap()
}

fn metadata(root: &Path, key: &str) -> Option<String> {
    database(root)
        .query_row(
            "SELECT value FROM index_metadata WHERE key = ?1",
            [key],
            |row| row.get(0),
        )
        .ok()
}

/// An indexed two-file project whose only call is `other` to `util`, with a
/// post-commit hook that runs the binary under test.
fn repo_with_commit_hook() -> tempfile::TempDir {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    // The synthetic home of the child processes lives inside the repository.
    write(root, ".git/info/exclude", "home/\n");
    fs::create_dir_all(root.join("src")).unwrap();
    write(root, "src/lib.rs", "mod other;\nmod util;\n");
    write(root, "src/main.rs", "fn main() {}\n");
    write(root, "src/util.rs", &helper(0));
    write(
        root,
        "src/other.rs",
        "pub fn caller() {\n    crate::util::helper();\n}\n",
    );
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);

    let hooks = root.join(".git").join("hooks");
    fs::create_dir_all(&hooks).unwrap();
    for hook in ["pre-commit", "pre-push", "commit-msg", "post-commit"] {
        let _ = fs::remove_file(hooks.join(hook));
    }
    git_add_and_commit_if_dirty(root, "ledgerful init");

    let exe = env!("CARGO_BIN_EXE_ledgerful").replace('\\', "/");
    let hook = hooks.join("post-commit");
    fs::write(
        &hook,
        format!("#!/bin/sh\nexec \"{exe}\" internal hook-post-commit\n"),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let status = Command::new("git")
        .args(["config", "core.hooksPath", ".git/hooks"])
        .current_dir(root)
        .status()
        .unwrap();
    assert!(status.success());
    tmp
}

/// The next hook does not build the links to tests: they took too long (0836).
fn make_links_slow(root: &Path) {
    database(root)
        .execute(
            "INSERT OR REPLACE INTO index_metadata (key, value) \
             VALUES ('test_links_build_ms', '600000')",
            [],
        )
        .unwrap();
}

/// `git commit` with the hook's process isolated like the other CLI children.
fn commit_with_hook(root: &Path, message: &str) {
    for args in [vec!["add", "-A"], vec!["commit", "-m", message]] {
        let mut git = Command::new("git");
        git.args(&args).current_dir(root);
        isolate_cli_env(&mut git, &synthetic_home(root));
        assert!(git.status().unwrap().success(), "git {args:?}");
    }
}

/// Commit an edit of the called file, which runs the hook, then edit it again.
fn commit_an_edit_and_edit_again(root: &Path) {
    write(root, "src/util.rs", &helper(1));
    commit_with_hook(root, "edit helper");
    write(root, "src/util.rs", &helper(2));
}

fn change_context(root: &Path) -> serde_json::Value {
    serde_json::from_str(ledgerful(root, &["change-context", "--json"]).trim()).unwrap()
}

fn notes(packet: &serde_json::Value) -> String {
    packet["blast"]["honestyNotes"].to_string()
}

#[test]
#[allow(non_snake_case)]
fn a_slow_graph_is_reported_incomplete_after_a_commit_until_it_is_rebuilt__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();
    database(root)
        .execute(
            "INSERT OR REPLACE INTO index_metadata (key, value) \
             VALUES ('call_graph_build_ms', '600000')",
            [],
        )
        .unwrap();

    commit_an_edit_and_edit_again(root);
    let packet = change_context(root);
    assert!(notes(&packet).contains(MISSING), "{packet}");
    assert!(notes(&packet).contains(COMMAND), "{packet}");
    assert!(
        !notes(&packet).contains("No reverse callers found"),
        "{packet}"
    );
    assert!(
        packet["nextActions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|action| action == COMMAND),
        "{packet}"
    );

    ledgerful(root, &["index", "--incremental"]);
    let packet = change_context(root);
    assert!(!notes(&packet).contains(MISSING), "{packet}");
    assert_eq!(packet["blast"]["mustTouchFileCount"], 1, "{packet}");

    // The sentence also stands beside callers that are listed.
    database(root)
        .execute_batch("DELETE FROM index_metadata WHERE key = 'call_graph_built'")
        .unwrap();
    let packet = change_context(root);
    assert!(notes(&packet).contains(MISSING), "{packet}");
    assert_eq!(packet["blast"]["mustTouchFileCount"], 1, "{packet}");
}

#[test]
#[allow(non_snake_case)]
fn the_commit_hook_keeps_a_fast_graph_complete__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();

    commit_an_edit_and_edit_again(root);
    assert_eq!(
        metadata(root, "call_graph_built").as_deref(),
        Some(ledgerful::index::call_graph::RESOLVE_RULES)
    );
    let packet = change_context(root);
    assert!(!notes(&packet).contains(MISSING), "{packet}");
    assert_eq!(packet["blast"]["mustTouchFileCount"], 1, "{packet}");
}

/// A graph that is called complete rests on known entry points: without them,
/// code that only `main` calls would be offered for deletion.
#[test]
#[allow(non_snake_case)]
fn the_commit_hook_keeps_the_entry_points_of_a_changed_file__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();

    write(
        root,
        "src/main.rs",
        "fn main() {\n    let _edited = 1;\n}\n",
    );
    commit_with_hook(root, "edit main");
    assert_eq!(
        metadata(root, "call_graph_built").as_deref(),
        Some(ledgerful::index::call_graph::RESOLVE_RULES)
    );
    let (kind, line_end): (String, i64) = database(root)
        .query_row(
            "SELECT entrypoint_kind, line_end FROM project_symbols WHERE symbol_name = 'main'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(line_end, 3, "the hook indexed the edited file");
    assert_eq!(kind, "ENTRYPOINT");
}

#[test]
#[allow(non_snake_case)]
fn dead_code_prune_waits_for_a_complete_graph_and_auto_index_builds_it__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();
    let prune_is_refused = |reason: &str| {
        let (stdout, stderr, code) = run_cli_isolated(root, &["dead-code", "--prune"]);
        assert_ne!(code, 0, "stdout={stdout}");
        assert!(stderr.contains("refused"), "{stderr}");
        assert!(stderr.contains(reason), "{stderr}");
    };
    let report = |args: &[&str]| -> serde_json::Value {
        serde_json::from_str(ledgerful(root, args).trim()).unwrap()
    };

    database(root)
        .execute_batch("DELETE FROM index_metadata WHERE key = 'call_graph_built'")
        .unwrap();
    prune_is_refused("incomplete");
    let (_, stderr, code) = run_cli_isolated(root, &["dead-code", "--explain", "src/util.rs"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stderr.contains("call graph is incomplete"), "{stderr}");
    assert_eq!(
        report(&["dead-code", "--json"])["callGraphState"],
        "incomplete"
    );

    database(root)
        .execute_batch(
            "DELETE FROM structural_edges; \
             DELETE FROM index_metadata WHERE key = 'call_graph_build_ms'",
        )
        .unwrap();
    prune_is_refused("never built");

    // No file changed: --auto-index builds the graph anyway.
    assert_eq!(
        report(&["dead-code", "--json", "--auto-index"])["callGraphState"],
        "complete"
    );
}

/// The filter of the test command that the quick check plans.
fn planned_tests(root: &Path) -> String {
    let out = ledgerful(root, &["verify", "--scope", "fast", "--dry-run", "--json"]);
    let plan: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(plan["refused"], false, "{plan}");
    let steps = plan["steps"].as_array().unwrap();
    steps.last().unwrap()["command"]
        .as_str()
        .unwrap()
        .to_string()
}

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

/// The freshness row that `tests --json` reports.
fn mapping_freshness(root: &Path) -> serde_json::Value {
    let out = ledgerful(root, &["tests", "src/util.rs", "--json"]);
    let report: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    report["freshness"].clone()
}

/// 0719: a commit deletes the links of the committed file to its tests. The
/// quick check builds them again, also when other files kept theirs, and until
/// then the reports say that links may be missing.
#[test]
#[allow(non_snake_case)]
fn a_commit_does_not_cost_the_quick_check_its_links_to_tests__slow() {
    const LINKS: &str = "Links to tests may be missing";
    let test = |name: &str| format!("#[test]\nfn {name}() {{}}\n");
    for other_file_keeps_links in [false, true] {
        let tmp = repo_with_commit_hook();
        let root = tmp.path();
        write(root, "Cargo.toml", MANIFEST);
        fs::create_dir_all(root.join("src/util")).unwrap();
        write(root, "src/util/tests.rs", &test("checks_util"));
        if other_file_keeps_links {
            fs::create_dir_all(root.join("src/other")).unwrap();
            write(root, "src/other/tests.rs", &test("checks_other"));
        }
        commit_with_hook(root, "add tests");
        ledgerful(root, &["index", "--incremental"]);
        assert_eq!(metadata(root, "test_links_missing"), None);

        make_links_slow(root);
        commit_an_edit_and_edit_again(root);
        assert!(metadata(root, "test_links_missing").is_some());
        let links: i64 = database(root)
            .query_row("SELECT COUNT(*) FROM test_mapping", [], |row| row.get(0))
            .unwrap();
        assert_eq!(links, i64::from(other_file_keeps_links));
        let packet = change_context(root);
        assert!(
            packet["testCoverage"]["notes"].to_string().contains(LINKS),
            "{packet}"
        );
        assert!(
            packet["nextActions"].to_string().contains(COMMAND),
            "{packet}"
        );
        let row = mapping_freshness(root);
        assert_eq!(row["status"], "stale", "{row}");
        let report = ledgerful(root, &["tests", "src/util.rs", "--json"]);
        assert!(!report.contains("no tests currently map"), "{report}");
        let dead_code = ledgerful(root, &["dead-code", "--json"]);
        assert!(dead_code.contains("testLinksMissing"), "{dead_code}");
        let (stdout, stderr, code) = run_cli_isolated(root, &["dead-code", "--prune"]);
        assert_ne!(code, 0, "stdout={stdout} stderr={stderr}");
        assert!(stderr.contains("refused"), "{stderr}");

        if other_file_keeps_links {
            write(root, "src/other.rs", "pub fn caller() {}\n");
        }
        let tests = planned_tests(root);
        assert!(tests.contains("test(util::tests::)"), "{tests}");
        assert_eq!(
            tests.contains("test(other::tests::)"),
            other_file_keeps_links,
            "{tests}"
        );
        assert_eq!(metadata(root, "test_links_missing"), None);
        let row = mapping_freshness(root);
        assert_eq!(row["status"], "available", "{row}");
        let dead_code = ledgerful(root, &["dead-code", "--json"]);
        assert!(!dead_code.contains("testLinksMissing"), "{dead_code}");
        let packet = change_context(root);
        assert!(
            !packet["testCoverage"]["notes"].to_string().contains(LINKS),
            "{packet}"
        );
    }
}

/// 0719: `dead-code --auto-index` builds missing links itself, and the quick
/// check with `--auto-index` fills an empty table.
#[test]
#[allow(non_snake_case)]
fn dead_code_auto_index_builds_missing_links_to_tests__slow() {
    let tmp = repo_with_commit_hook();
    let root = tmp.path();
    write(root, "Cargo.toml", MANIFEST);
    fs::create_dir_all(root.join("src/util")).unwrap();
    write(root, "src/util/tests.rs", "#[test]\nfn checks_util() {}\n");
    commit_with_hook(root, "add tests");
    ledgerful(root, &["index", "--incremental"]);
    make_links_slow(root);
    commit_an_edit_and_edit_again(root);
    assert!(metadata(root, "test_links_missing").is_some());

    let out = ledgerful(root, &["dead-code", "--auto-index", "--json"]);
    assert!(!out.contains("testLinksMissing"), "{out}");
    assert_eq!(metadata(root, "test_links_missing"), None);
    let links: i64 = database(root)
        .query_row("SELECT COUNT(*) FROM test_mapping", [], |row| row.get(0))
        .unwrap();
    assert!(links > 0);

    // Release 0.2.25 could leave an empty table without the mark.
    database(root)
        .execute("DELETE FROM test_mapping", [])
        .unwrap();
    let args = [
        "verify",
        "--scope",
        "fast",
        "--dry-run",
        "--json",
        "--auto-index",
    ];
    let plan: serde_json::Value = serde_json::from_str(ledgerful(root, &args).trim()).unwrap();
    assert_eq!(plan["refused"], false, "{plan}");
}
