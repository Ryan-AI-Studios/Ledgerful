//! Clean output in a young project (0854).

use std::fs;
use std::path::PathBuf;
use tempfile::{TempDir, tempdir};

use crate::common::{git_add_and_commit, isolated_command, nested_repo_root, setup_git_repo};

const SHORT_HISTORY: &str = "Temporal analysis not run: found 1 commit, need at least 10.";
const NOT_BUILT: &str = "The call graph has not been built for this project. \
                         Run `ledgerful index --analyze-graph`.";

/// One commit, `init`, and one uncommitted change.
struct Project {
    tmp: TempDir,
    root: PathBuf,
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Project {
    fn new() -> Self {
        let tmp = tempdir().unwrap();
        let root = nested_repo_root(tmp.path());
        setup_git_repo(&root);
        fs::write(root.join("m.py"), "def a():\n    return 1\n").unwrap();
        git_add_and_commit(&root, "initial");
        let project = Self { tmp, root };
        project.ok(&["init"]);
        fs::write(
            project.root.join("m.py"),
            "def a():\n    return 1\n\ndef b():\n    return 2\n",
        )
        .unwrap();
        project
    }

    fn run_env(&self, args: &[&str], env: &[(&str, &str)]) -> Run {
        let mut command = isolated_command(
            env!("CARGO_BIN_EXE_ledgerful"),
            &self.tmp.path().join("home"),
        );
        command
            .args(args)
            .current_dir(&self.root)
            .env_remove("RUST_LOG")
            .env("LEDGERFUL_NON_INTERACTIVE", "1")
            .env("LEDGERFUL_NO_NETWORK", "1");
        for (key, value) in env {
            command.env(key, value);
        }
        let output = command.output().unwrap();
        Run {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn run(&self, args: &[&str]) -> Run {
        self.run_env(args, &[])
    }

    fn ok(&self, args: &[&str]) -> Run {
        let run = self.run(args);
        assert_eq!(run.code, 0, "{args:?}: {}{}", run.stdout, run.stderr);
        run
    }
}

fn assert_said_once(stderr: &str) {
    assert_eq!(stderr.matches(SHORT_HISTORY).count(), 1, "{stderr}");
    assert!(!stderr.contains("Temporal analysis failed"), "{stderr}");
    assert!(!stderr.contains("Temporal prediction degraded"), "{stderr}");
    assert!(!stderr.contains("Temporal coupling data"), "{stderr}");
    assert!(!stderr.contains("ledgerful::"), "{stderr}");
    assert!(!stderr.contains('\x1b'), "{stderr}");
}

#[test]
fn short_history_is_said_once_and_is_not_a_log_warning() {
    let project = Project::new();

    for args in [
        &["change-context"][..],
        &["impact"],
        &["impact", "--out", "impact.json"],
        &["scan", "--impact"],
        &["scan", "--impact", "--out", "scan.json"],
    ] {
        assert_said_once(&project.ok(args).stderr);
    }
    let verbose = project.ok(&["--verbose", "change-context"]).stderr;
    assert_eq!(verbose.matches(SHORT_HISTORY).count(), 1, "{verbose}");
    let json = project.ok(&["change-context", "--json"]);
    assert!(json.stdout.contains(SHORT_HISTORY), "{}", json.stdout);
    assert!(!json.stderr.contains(SHORT_HISTORY), "{}", json.stderr);

    // Both read the report that `impact` saved. The exit code depends on the
    // verification plan, which is not what this test is about.
    for args in [
        &["verify", "--scope", "fast"][..],
        &["verify", "--scope", "fast", "--dry-run"],
    ] {
        assert_said_once(&project.run(args).stderr);
    }
}

#[test]
fn log_lines_are_short_unless_detail_is_asked_for() {
    let project = Project::new();
    // `ask` logs this warning when a backend is configured and there is no
    // semantic index.
    let config = project.root.join(".ledgerful").join("config.toml");
    let text = fs::read_to_string(&config).unwrap();
    let configured = text.replacen(
        "\n[local_model]",
        "\n[local_model]\nembedding_url = \"http://127.0.0.1:9\"",
        1,
    );
    assert_ne!(configured, text);
    fs::write(&config, configured).unwrap();
    let message = "Semantic context skipped";

    let plain = project.run(&["ask", "what changed"]).stderr;
    let short = format!("WARN {message}");
    // Nothing stands before the level, so no time either.
    assert!(
        plain
            .lines()
            .any(|line| line.trim_start().starts_with(&short)),
        "{plain}"
    );
    assert!(!plain.contains("ledgerful::"), "{plain}");
    assert!(!plain.contains('\x1b'), "{plain}");

    for detailed in [
        project.run(&["--verbose", "ask", "what changed"]),
        project.run_env(&["ask", "what changed"], &[("RUST_LOG", "warn")]),
    ] {
        let stderr = detailed.stderr;
        let line = stderr.lines().find(|line| line.contains(message));
        // Time, level, module path (after the span with `--verbose`), message.
        // No color codes in a pipe.
        assert!(
            line.is_some_and(|line| line.starts_with("20")
                && line.contains(" WARN ")
                && line.contains("ledgerful::commands::ask::gather: ")),
            "{stderr}"
        );
        assert!(!stderr.contains('\x1b'), "{stderr}");
    }
}

#[test]
fn viz_and_export_say_when_the_call_graph_was_not_built() {
    // The project has no calls at all.
    let project = Project::new();
    project.ok(&["index"]);
    let viz: &[&str] = &["viz"];
    let export: &[&str] = &["graph", "export", "--format", "cypher"];

    for args in [viz, export] {
        let run = project.ok(args);
        assert!(run.stderr.contains(NOT_BUILT), "{args:?}: {}", run.stderr);
        assert!(!run.stdout.contains(NOT_BUILT), "{args:?}: {}", run.stdout);
    }

    project.ok(&["index", "--analyze-graph"]);
    for args in [viz, export] {
        let run = project.ok(args);
        assert!(!run.stderr.contains(NOT_BUILT), "{args:?}: {}", run.stderr);
    }
}
