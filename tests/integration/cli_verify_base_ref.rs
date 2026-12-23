//! 0718: `verify --scope fast --base-ref <ref>` checks committed changes too.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::{TempDir, tempdir};

use crate::common::{git_add_and_commit, setup_git_repo};

fn verify(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ledgerful"))
        .arg("verify")
        .args(args)
        .current_dir(root)
        .env("LEDGERFUL_NON_INTERACTIVE", "1")
        .env_remove("LEDGERFUL_STATE_DIR")
        .output()
        .expect("spawn ledgerful")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn json(out: &Output) -> serde_json::Value {
    let stdout = text(&out.stdout);
    serde_json::from_str(stdout.trim()).unwrap_or_else(|err| {
        panic!(
            "one JSON object expected: {err}; stdout={stdout:?} stderr={}",
            text(&out.stderr)
        )
    })
}

fn commands(value: &serde_json::Value) -> Vec<String> {
    value["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .map(|step| step["command"].as_str().expect("command").to_string())
        .collect()
}

fn write(root: &Path, path: &str, body: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("parent")).expect("dirs");
    fs::write(full, body).expect("write");
}

fn rev_parse(root: &Path, rev: &str) -> String {
    let out = Command::new("git")
        .args(["rev-parse", rev])
        .current_dir(root)
        .output()
        .expect("git rev-parse");
    assert!(out.status.success(), "{}", text(&out.stderr));
    text(&out.stdout).trim().to_string()
}

fn tag_base(root: &Path) {
    let out = Command::new("git")
        .args(["branch", "base"])
        .current_dir(root)
        .output()
        .expect("git branch");
    assert!(out.status.success(), "{}", text(&out.stderr));
}

/// A committed Python project with a branch `base` at its only commit.
fn python_repo() -> TempDir {
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path();
    setup_git_repo(root);
    write(root, ".gitignore", ".ledgerful/\n");
    write(root, "pyproject.toml", "[project]\nname = \"fx\"\n");
    write(root, "src/pkg/mod.py", "def value():\n    return 1\n");
    write(root, "src/pkg/test_mod.py", "def test_value():\n    pass\n");
    git_add_and_commit(root, "init");
    tag_base(root);
    tmp
}

const FAST_DRY_JSON: [&str; 4] = ["--scope", "fast", "--dry-run", "--json"];
const FAST_BASE_DRY_JSON: [&str; 6] = [
    "--scope",
    "fast",
    "--dry-run",
    "--json",
    "--base-ref",
    "base",
];

#[test]
fn cli_verify_base_ref_committed_change_plans_what_the_uncommitted_change_did() {
    let repo = python_repo();
    let root = repo.path();
    write(root, "src/pkg/mod.py", "def value():\n    return 2\n");

    let before = json(&verify(root, &FAST_DRY_JSON));
    assert_eq!(commands(&before), ["python -m pytest src/pkg/test_mod.py"]);
    assert!(before.get("baseRef").is_none(), "{before}");
    assert!(before.get("baseCommit").is_none(), "{before}");

    git_add_and_commit(root, "change");
    let without = json(&verify(root, &FAST_DRY_JSON));
    assert!(commands(&without).is_empty(), "{without}");

    let after = json(&verify(root, &FAST_BASE_DRY_JSON));
    assert_eq!(commands(&after), commands(&before), "{after}");
    assert_eq!(after["baseRef"], "base", "{after}");
    assert_eq!(after["baseCommit"], rev_parse(root, "base"), "{after}");
    assert!(after.get("baseUsed").is_none(), "{after}");
}

#[test]
fn cli_verify_base_ref_joins_committed_uncommitted_and_untracked_tests() {
    let repo = python_repo();
    let root = repo.path();
    write(root, "src/pkg/mod.py", "def value():\n    return 2\n");
    git_add_and_commit(root, "change");
    write(root, "src/pkg/test_new.py", "def test_new():\n    pass\n");

    let value = json(&verify(root, &FAST_BASE_DRY_JSON));
    assert_eq!(
        commands(&value),
        ["python -m pytest src/pkg/test_mod.py src/pkg/test_new.py"],
        "{value}"
    );
}

#[test]
fn cli_verify_base_ref_nothing_changed_says_so_and_names_the_base() {
    let repo = python_repo();
    let root = repo.path();

    let human = verify(root, &["--scope", "fast", "--base-ref", "base"]);
    assert!(human.status.success(), "{}", text(&human.stderr));
    let stdout = text(&human.stdout);
    assert!(
        stdout.contains("Compared with base (merge base "),
        "{stdout}"
    );
    assert!(
        stdout.contains("found no changes since the base that it examines."),
        "{stdout}"
    );
    assert!(!stdout.contains("uncommitted changes that it"), "{stdout}");

    let value = json(&verify(
        root,
        &["--scope", "fast", "--json", "--base-ref", "base"],
    ));
    assert_eq!(value["fastCheck"]["reason"], "no-changes-since-base");
    assert_eq!(value["baseRef"], "base", "{value}");
}

#[test]
fn cli_verify_base_ref_full_fallback_checks_whitespace_from_the_base() {
    let repo = python_repo();
    let root = repo.path();
    write(root, "src/pkg/alone.py", "x = 1\n");
    git_add_and_commit(root, "module without a test");

    let mut args = FAST_BASE_DRY_JSON.to_vec();
    args.push("--allow-full-fallback");
    let value = json(&verify(root, &args));
    let wanted = format!("git diff --check {}", rev_parse(root, "base"));
    assert!(commands(&value).contains(&wanted), "{value}");
}

#[test]
fn cli_verify_base_ref_committed_rust_source_is_not_a_clean_tree() {
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path();
    setup_git_repo(root);
    write(root, ".gitignore", ".ledgerful/\n");
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"fx\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(root, "src/lib.rs", "pub fn x() {}\n");
    git_add_and_commit(root, "init");
    tag_base(root);
    write(root, "src/lib.rs", "pub fn x() { let _ = 1; }\n");
    git_add_and_commit(root, "change");

    let out = verify(root, &FAST_BASE_DRY_JSON);
    assert!(!out.status.success(), "unmapped source must refuse");
    let value = json(&out);
    assert_eq!(value["refused"], true, "{value}");
    assert_eq!(value["cleanTree"], false, "{value}");
    assert_eq!(value["baseRef"], "base", "{value}");
}

#[test]
fn cli_verify_base_ref_configured_steps_say_the_base_was_not_used() {
    let repo = python_repo();
    let root = repo.path();
    write(
        root,
        ".ledgerful/config.toml",
        "[[verify.steps]]\ndescription = \"version\"\ncommand = \"git --version\"\n",
    );

    let value = json(&verify(root, &FAST_BASE_DRY_JSON));
    assert_eq!(value["baseUsed"], false, "{value}");

    let human = verify(
        root,
        &["--scope", "fast", "--dry-run", "--base-ref", "base"],
    );
    let stdout = text(&human.stdout);
    assert!(stdout.contains("was not used"), "{stdout}");
}

#[test]
fn cli_verify_base_ref_refuses_bad_refs_and_other_modes() {
    let repo = python_repo();
    let root = repo.path();
    let cases: [&[&str]; 6] = [
        &["--scope", "fast", "--base-ref", "no-such-ref"],
        &["--scope", "fast", "--base-ref=--output=x"],
        &["--scope", "full", "--base-ref", "base"],
        &["--base-ref", "base"],
        &["--scope", "fast", "--base-ref", "base", "--health"],
        &["--scope", "fast", "--base-ref", "base", "git --version"],
    ];
    for args in cases {
        let out = verify(root, args);
        assert!(!out.status.success(), "{args:?}: {}", text(&out.stdout));
        assert!(
            !text(&out.stdout).contains("Verification passed"),
            "{args:?}"
        );
        assert!(
            text(&out.stderr).contains("--base-ref"),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
}
