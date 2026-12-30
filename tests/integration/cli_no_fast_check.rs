//! 0855: a project without a fast planner gets advice that works.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::{TempDir, tempdir};

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_env, setup_git_repo};

/// The user folder is the empty tempdir above the repository, so `init` writes
/// the built-in config and not a `default-config.toml` of the machine.
fn run(root: &Path, args: &[&str]) -> (String, String, i32) {
    let home = root
        .parent()
        .expect("nested repo root")
        .display()
        .to_string();
    run_cli_env(
        root,
        args,
        &[
            ("LEDGERFUL_NON_INTERACTIVE", "1"),
            ("HOME", home.as_str()),
            ("USERPROFILE", home.as_str()),
        ],
    )
}

/// A committed Java project, initialised by the program, with one change.
fn java_project() -> (TempDir, PathBuf) {
    let tmp = tempdir().expect("tempdir");
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    fs::write(root.join("Main.java"), "class Main {}\n").expect("write Main.java");
    git_add_and_commit(&root, "init");
    let (stdout, stderr, code) = run(&root, &["init"]);
    assert_eq!(code, 0, "init failed: {stdout}\n{stderr}");
    fs::write(root.join("Main.java"), "class Main { int a; }\n").expect("change Main.java");
    (tmp, root)
}

fn read_config(root: &Path) -> String {
    fs::read_to_string(root.join(".ledgerful").join("config.toml")).expect("read config")
}

fn write_config(root: &Path, config: &str) {
    fs::write(root.join(".ledgerful").join("config.toml"), config).expect("write config");
}

/// Replace the live mode line that `init` wrote.
fn set_mode_line(config: &str, mode_line: &str) -> String {
    assert!(
        config.lines().any(|line| line == "mode = \"auto\""),
        "init config has no auto mode line: {config}"
    );
    config
        .lines()
        .map(|line| {
            if line == "mode = \"auto\"" {
                mode_line
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_passes_with(root: &Path, command: &str) {
    let (stdout, stderr, code) = run(root, &["verify", "--scope", "fast"]);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains(command), "{command} did not run: {stdout}");
}

#[test]
fn refusal_without_a_planner_names_only_advice_that_helps() {
    let (_tmp, root) = java_project();

    let (stdout, stderr, code) = run(&root, &["verify", "--scope", "fast"]);

    assert_eq!(code, 1, "stdout={stdout}\nstderr={stderr}");
    assert!(
        stdout.contains("this project is none of these"),
        "reason: {stdout}"
    );
    assert!(
        stdout.contains("Next: ledgerful verify --scope full"),
        "next list: {stdout}"
    );
    for banned in ["Cargo", "5-8 min", "ledgerful index", "--auto-index"] {
        assert!(!stdout.contains(banned), "{banned} in: {stdout}");
    }
}

#[test]
fn printed_config_lines_make_the_fast_check_pass() {
    let (_tmp, root) = java_project();
    let (stdout, _, _) = run(&root, &["verify", "--scope", "fast"]);

    let mut printed: Vec<&str> = Vec::new();
    for line in stdout.lines().map(str::trim) {
        if printed.is_empty() && line != "[verify]" {
            continue;
        }
        printed.push(line);
        if line.starts_with("command = ") {
            break;
        }
    }
    let mode_line = *printed
        .iter()
        .find(|line| line.starts_with("mode = "))
        .expect("printed mode line");
    let step_at = printed
        .iter()
        .position(|line| *line == "[[verify.steps]]")
        .expect("printed step table");
    let step = printed[step_at..].join("\n");
    assert!(step.contains("<your test command>"), "step: {step}");
    let step = step.replace("<your test command>", "git --version");

    let config = set_mode_line(&read_config(&root), mode_line);
    write_config(&root, &format!("{config}\n\n{step}\n"));

    assert_passes_with(&root, "git --version");
}

#[test]
fn commented_example_in_the_init_config_works_when_uncommented() {
    let (_tmp, root) = java_project();
    let mut left = 0;
    let config = read_config(&root)
        .lines()
        .map(|line| {
            if line == "# [[verify.steps]]" {
                // The table header and its three keys.
                left = 4;
            }
            if left == 0 {
                return line;
            }
            left -= 1;
            line.strip_prefix("# ").expect("commented example line")
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        config.lines().any(|line| line == "[[verify.steps]]"),
        "no example in: {config}"
    );

    write_config(&root, &set_mode_line(&config, "mode = \"explicit\""));

    assert_passes_with(&root, "git diff --check");
}

/// The Node planner reads no index either.
#[test]
fn node_refusal_names_no_index_command() {
    let tmp = tempdir().expect("tempdir");
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    fs::write(
        root.join("package.json"),
        "{\"name\":\"x\",\"version\":\"1.0.0\",\"scripts\":{\"test\":\"node --test\"}}\n",
    )
    .expect("write package.json");
    fs::write(root.join("cart.js"), "exports.a = 1;\n").expect("write cart.js");
    git_add_and_commit(&root, "base");
    let (stdout, stderr, code) = run(&root, &["init"]);
    assert_eq!(code, 0, "init failed: {stdout}\n{stderr}");
    fs::write(root.join("cart.js"), "exports.a = 2;\n").expect("change cart.js");

    let (stdout, stderr, code) = run(&root, &["verify", "--scope", "fast"]);

    assert_eq!(code, 1, "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("no test file found"), "reason: {stdout}");
    assert!(stdout.contains("mode = \"explicit\""), "next: {stdout}");
    assert!(!stdout.contains("ledgerful index"), "{stdout}");
}

/// This refusal comes before the planners, from the files on disk.
#[test]
fn a_changed_file_that_python_code_reads_names_no_index_command() {
    let tmp = tempdir().expect("tempdir");
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    fs::write(
        root.join("pyproject.toml"),
        "[project]\nname = \"x\"\nversion = \"0\"\n",
    )
    .expect("write pyproject.toml");
    fs::create_dir(root.join("templates")).expect("create templates");
    fs::write(root.join("templates/message.txt"), "hi\n").expect("write message.txt");
    fs::write(
        root.join("app.py"),
        "text = open(\"templates/message.txt\").read()\n",
    )
    .expect("write app.py");
    git_add_and_commit(&root, "base");
    let (stdout, stderr, code) = run(&root, &["init"]);
    assert_eq!(code, 0, "init failed: {stdout}\n{stderr}");
    fs::write(root.join("templates/message.txt"), "hello\n").expect("change message.txt");

    let (stdout, stderr, code) = run(&root, &["verify", "--scope", "fast"]);

    assert_eq!(code, 1, "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("non-Rust embedded read"), "{stdout}");
    assert!(stdout.contains("mode = \"explicit\""), "next: {stdout}");
    assert!(!stdout.contains("ledgerful index"), "{stdout}");
}
