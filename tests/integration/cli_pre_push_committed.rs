//! 0721: `[verify] pre_push = "committed"` with real pushes to a local bare
//! repository. A stand-in takes the place of python; no real test tool runs.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

use crate::cli_verify_assurance::install_program;
use crate::common::isolate_cli_env;

/// Logs its arguments and whether the hook's variable reached it.
const STAND_IN: &str = r#"use std::io::Write;
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let hook = if std::env::var_os("LEDGERFUL_PRE_PUSH").is_some() {
        "set"
    } else {
        "unset"
    };
    if let Some(path) = std::env::var_os("PRE_PUSH_SHIM_LOG") {
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "hook-var={hook} {}", args.join(" "));
        }
    }
    if std::env::var_os("PRE_PUSH_SHIM_FAIL").is_some() {
        std::process::exit(1);
    }
}
"#;

const COMMITTED: &str = "[verify]\npre_push = \"committed\"\n";
const ENFORCE: &str = "[verify]\npre_push = \"committed\"\n\n[gate]\nmode = \"enforce\"\n";
const PYTEST: &str = "hook-var=unset -m pytest src/pkg/test_mod.py";
const UNCOMMITTED_ONLY: &str = "Running the check of uncommitted changes only.";
const NOTHING_UNCOMMITTED: &str =
    "found no uncommitted changes that it examines. Committed changes are not checked.";

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    remote: PathBuf,
    home: PathBuf,
    shim: PathBuf,
    log: PathBuf,
}

impl Fixture {
    /// A Python project on `main`, pushed to a bare repository, then given the
    /// product pre-push verify block.
    fn new(config: &str) -> Self {
        Self::with_project(
            config,
            "python",
            &[
                ("pyproject.toml", "[project]\nname = \"fx\"\n"),
                ("src/pkg/mod.py", "def value():\n    return 1\n"),
                ("src/pkg/test_mod.py", "def test_value():\n    pass\n"),
            ],
        )
    }

    /// Like [`Fixture::new`], for the given stand-in tool and project files.
    fn with_project(config: &str, tool: &str, files: &[(&str, &str)]) -> Self {
        let tmp = tempdir().expect("tempdir");
        let root = tmp.path().join("work");
        let remote = tmp.path().join("remote.git");
        let home = tmp.path().join("home");
        let shim = tmp.path().join("shim");
        for dir in [&root, &remote, &home, &shim] {
            fs::create_dir_all(dir).expect("fixture dir");
        }
        fs::write(home.join("gitconfig"), "").expect("git config");
        install_program(&shim, tool, STAND_IN);
        let log = tmp.path().join("tool.log");
        let fixture = Self {
            _tmp: tmp,
            root,
            remote,
            home,
            shim,
            log,
        };

        fixture.git_in(&fixture.remote, &["init", "--bare"]);
        fixture.git(&["init"]);
        fixture.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        fixture.git(&["config", "user.email", "test@test.com"]);
        fixture.git(&["config", "user.name", "Test User"]);
        fixture.write(".gitignore", ".ledgerful/\n");
        for (path, body) in files {
            fixture.write(path, body);
        }
        fixture.write(".ledgerful/config.toml", config);
        fixture.commit("init");
        let remote = fixture.remote.to_string_lossy().replace('\\', "/");
        fixture.git(&["remote", "add", "origin", &remote]);
        fixture.git(&["push", "origin", "main"]);
        fixture.write_hook(&ledgerful::commands::hook_template::verify_gate_block(
            "git push --no-verify",
        ));
        fixture
    }

    fn command(&self, program: &str, dir: &Path) -> Command {
        let bin = Path::new(env!("CARGO_BIN_EXE_ledgerful"))
            .parent()
            .expect("binary dir")
            .to_path_buf();
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            [self.shim.clone(), bin]
                .into_iter()
                .chain(std::env::split_paths(&inherited)),
        )
        .expect("PATH");
        let mut command = Command::new(program);
        command.current_dir(dir);
        isolate_cli_env(&mut command, &self.home);
        command
            .env("PATH", path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.home.join("gitconfig"))
            .env("LEDGERFUL_NON_INTERACTIVE", "1")
            .env("PRE_PUSH_SHIM_LOG", &self.log)
            .env_remove("LEDGERFUL_PRE_PUSH");
        command
    }

    fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        let out = self
            .command("git", dir)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(out.status.success(), "git {args:?}: {}", combined(&out));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn git(&self, args: &[&str]) -> String {
        self.git_in(&self.root, args)
    }

    fn write(&self, path: &str, body: &str) {
        let full = self.root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("dirs");
        fs::write(full, body).expect("write");
    }

    /// Commit everything and return the commit.
    fn commit(&self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn write_hook(&self, block: &str) {
        let hook = self.root.join(".git").join("hooks").join("pre-push");
        fs::create_dir_all(hook.parent().expect("hooks")).expect("hooks dir");
        fs::write(&hook, format!("#!/usr/bin/env bash\n\n{block}")).expect("hook");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("chmod");
        }
    }

    /// `git push <args>`: whether it succeeded, and everything it printed.
    fn push(&self, args: &[&str]) -> (bool, String) {
        let out = self
            .command("git", &self.root)
            .arg("push")
            .args(args)
            .output()
            .expect("spawn git push");
        (out.status.success(), combined(&out))
    }

    fn push_ok(&self, args: &[&str]) -> String {
        let (ok, output) = self.push(args);
        assert!(ok, "push {args:?}: {output}");
        output
    }

    fn log_lines(&self) -> Vec<String> {
        fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn pytest_runs(&self) -> usize {
        self.log_lines()
            .iter()
            .filter(|line| line.contains("pytest"))
            .count()
    }

    fn remote_has(&self, branch: &str) -> bool {
        self.command("git", &self.remote)
            .args(["rev-parse", "--verify", "--quiet"])
            .arg(format!("refs/heads/{branch}"))
            .output()
            .expect("spawn git")
            .status
            .success()
    }
}

fn combined(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn compared_with(name: &str, merge_base: &str) -> String {
    format!("Compared with {name} (merge base {})", &merge_base[..12])
}

#[test]
#[allow(non_snake_case)]
fn cli_pre_push_committed_checks_the_pushed_commits__slow() {
    let fixture = Fixture::new(COMMITTED);
    let init = fixture.git(&["rev-parse", "HEAD"]);

    // A new branch: compared with the default branch of the remote.
    fixture.git(&["checkout", "-b", "feature"]);
    fixture.write("src/pkg/mod.py", "def value():\n    return 2\n");
    fixture.commit("change");
    // Two new branches at one commit are one run.
    fixture.git(&["branch", "twin"]);
    let output = fixture.push_ok(&["origin", "feature", "twin"]);
    assert!(
        output.contains(&compared_with("origin/main", &init)),
        "{output}"
    );
    assert_eq!(fixture.log_lines(), [PYTEST], "{output}");
    let saved: Value = serde_json::from_str(
        &fs::read_to_string(fixture.root.join(".ledgerful/reports/latest-verify.json"))
            .expect("saved run"),
    )
    .expect("JSON");
    assert_eq!(
        saved["coverage"],
        json!({"scope":"fast","baseRef":"origin/main","baseCommit":init}),
        "{saved}"
    );

    // A push with nothing new: Git still runs the hook, with no ref lines.
    let output = fixture.push_ok(&["origin", "feature"]);
    assert!(
        output.contains("Git passed no ref lines: nothing new is pushed"),
        "{output}"
    );
    assert!(output.contains(NOTHING_UNCOMMITTED), "{output}");
    assert!(
        output.contains("If something new was pushed, it was not checked, see above."),
        "{output}"
    );
    assert_eq!(fixture.pytest_runs(), 1, "{output}");

    // A second push: only what the remote does not have, here a document.
    let first = fixture.git(&["rev-parse", "HEAD"]);
    fixture.write("README.md", "# fx\n");
    let second = fixture.commit("document");
    let output = fixture.push_ok(&["origin", "feature"]);
    assert!(
        output.contains(&compared_with(&first[..12], &first)),
        "{output}"
    );
    assert_eq!(fixture.pytest_runs(), 1, "{output}");

    // A forced push: compared from where the two histories part.
    fixture.git(&["reset", "--hard", &init]);
    fixture.write("src/pkg/mod.py", "def value():\n    return 3\n");
    let forced = fixture.commit("rewritten");
    let output = fixture.push_ok(&["--force", "origin", "feature"]);
    assert!(
        output.contains(&compared_with(&second[..12], &init)),
        "{output}"
    );
    assert_eq!(fixture.pytest_runs(), 2, "{output}");

    // Two refs: one run from the common base of both.
    fixture.write("README.md", "# fx\n");
    fixture.commit("document again");
    assert_ne!(forced, init);
    let output = fixture.push_ok(&["origin", "HEAD:feature", "HEAD:fresh"]);
    assert!(
        output.contains(&compared_with(&init[..12], &init)),
        "{output}"
    );
    assert_eq!(fixture.pytest_runs(), 3, "{output}");

    // A tag is named as not checked; a deletion pushes no work.
    fixture.git(&["tag", "v1"]);
    for (args, tag) in [(["origin", "v1"], true), (["origin", ":fresh"], false)] {
        let output = fixture.push_ok(&args);
        assert!(output.contains(UNCOMMITTED_ONLY), "{args:?}: {output}");
        assert!(output.contains(NOTHING_UNCOMMITTED), "{args:?}: {output}");
        assert!(!output.contains("Compared with"), "{args:?}: {output}");
        for text in [
            "Not checked: refs/tags/v1 is a tag.",
            "Not everything that is pushed was checked",
        ] {
            assert_eq!(output.contains(text), tag, "{args:?}: {output}");
        }
    }

    // Another branch than the one checked out is named and not checked.
    fixture.git(&["checkout", "-b", "other", "main"]);
    fixture.write("src/pkg/mod.py", "def value():\n    return 4\n");
    fixture.commit("other");
    fixture.git(&["checkout", "main"]);
    let output = fixture.push_ok(&["origin", "other"]);
    assert!(
        output.contains("Not checked: refs/heads/other is not the commit checked out"),
        "{output}"
    );
    assert!(output.contains(UNCOMMITTED_ONLY), "{output}");
    assert_eq!(fixture.pytest_runs(), 3, "{output}");
}

#[test]
#[allow(non_snake_case)]
fn cli_pre_push_committed_refusal_blocks_only_in_enforce__slow() {
    let fixture = Fixture::new(COMMITTED);
    fixture.git(&["checkout", "-b", "untested"]);
    fixture.write("src/pkg/alone.py", "x = 1\n");
    fixture.commit("module without a test");

    let refused = |output: &str| {
        assert!(output.contains("Nothing was verified:"), "{output}");
        assert!(output.contains("ledgerful verify --scope full"), "{output}");
        assert!(!output.contains("Verification passed"), "{output}");
    };
    let output = fixture.push_ok(&["origin", "untested"]);
    refused(&output);
    assert!(output.contains("The push is not blocked"), "{output}");
    assert!(
        !fixture
            .root
            .join(".ledgerful/reports/latest-verify.json")
            .exists(),
        "a refused run saves nothing"
    );

    fixture.write(".ledgerful/config.toml", ENFORCE);
    let (ok, output) = fixture.push(&["origin", "untested:blocked"]);
    assert!(!ok, "{output}");
    refused(&output);
    assert!(output.contains("Push blocked"), "{output}");
    assert!(!fixture.remote_has("blocked"), "{output}");

    // A base that cannot be compared is a refusal too.
    fixture.write(".ledgerful/config.toml", COMMITTED);
    fixture.git(&["checkout", "--orphan", "lone"]);
    fixture.commit("unrelated history");
    let output = fixture.push_ok(&["origin", "lone"]);
    refused(&output);
    assert!(output.contains("no merge base"), "{output}");
    assert_eq!(fixture.pytest_runs(), 0, "{output}");
}

#[test]
#[allow(non_snake_case)]
fn cli_pre_push_committed_failed_check_blocks_the_push__slow() {
    for config in [COMMITTED, ENFORCE] {
        let fixture = Fixture::new(config);
        fixture.git(&["checkout", "-b", "broken"]);
        fixture.write("src/pkg/mod.py", "def value():\n    return 2\n");
        fixture.commit("change");

        let out = fixture
            .command("git", &fixture.root)
            .args(["push", "origin", "broken"])
            .env("PRE_PUSH_SHIM_FAIL", "1")
            .output()
            .expect("spawn git push");
        let output = combined(&out);
        assert!(!out.status.success(), "{config}: {output}");
        assert!(
            output.contains("Push blocked by verification failure."),
            "{config}: {output}"
        );
        assert!(!output.contains("Nothing was verified"), "{output}");
        assert_eq!(fixture.pytest_runs(), 1, "{config}: {output}");
        assert!(!fixture.remote_has("broken"), "{config}: {output}");
    }
}

/// The hook is run directly, so that standard output is its own.
#[test]
#[allow(non_snake_case)]
fn cli_pre_push_passing_run_ends_by_naming_unchecked_work__slow() {
    let fixture = Fixture::with_project(
        COMMITTED,
        "cargo",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("src/lib.rs", "pub fn x() {}\n"),
        ],
    );
    fixture.git(&["checkout", "-b", "other"]);
    fixture.write("src/lib.rs", "pub fn x() { let _ = 1; }\n");
    fixture.commit("other");
    let other = fixture.git(&["rev-parse", "HEAD"]);
    fixture.git(&["checkout", "main"]);

    let mut child = fixture
        .command(env!("CARGO_BIN_EXE_ledgerful"), &fixture.root)
        .args(["verify", "--scope", "fast"])
        .env("LEDGERFUL_PRE_PUSH", "origin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ledgerful");
    let zero = "0".repeat(40);
    let line = format!(
        "refs/heads/other {} refs/heads/other {zero}\n",
        other.trim()
    );
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(line.as_bytes())
        .expect("ref lines");
    let out = child.wait_with_output().expect("ledgerful");
    let output = combined(&out);
    assert_eq!(out.status.code(), Some(0), "{output}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout.lines().rfind(|line| !line.trim().is_empty()),
        Some("[Ledgerful] Not everything that is pushed was checked, see above."),
        "{output}"
    );
    let log = fixture.log_lines();
    for tool in [" fmt ", " clippy "] {
        assert!(log.iter().any(|line| line.contains(tool)), "{log:?}");
    }
}

/// Crates below the root and no root `Cargo.toml`: a clean tree plans no step.
#[test]
#[allow(non_snake_case)]
fn cli_pre_push_rust_run_without_steps_does_not_read_as_passed__slow() {
    let fixture = Fixture::with_project(
        COMMITTED,
        "cargo",
        &[
            (
                "crates/a/Cargo.toml",
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("crates/a/src/lib.rs", "pub fn x() {}\n"),
        ],
    );
    fixture.git(&["checkout", "-b", "other"]);
    fixture.write("crates/a/src/lib.rs", "pub fn x() { let _ = 1; }\n");
    fixture.commit("other");
    fixture.git(&["checkout", "main"]);

    let output = fixture.push_ok(&["origin", "other"]);
    assert!(
        output.contains("Not checked: refs/heads/other is not the commit checked out"),
        "{output}"
    );
    assert!(output.contains("No checks ran:"), "{output}");
    assert!(
        output
            .lines()
            .all(|line| !line.starts_with("Verification passed")),
        "{output}"
    );
    assert!(
        fixture
            .log_lines()
            .iter()
            .all(|line| !line.contains(" fmt ") && !line.contains(" clippy ")),
        "{:?}",
        fixture.log_lines()
    );
    let saved: Value = serde_json::from_str(
        &fs::read_to_string(fixture.root.join(".ledgerful/reports/latest-verify.json"))
            .expect("saved run"),
    )
    .expect("JSON");
    assert_eq!(saved["noChecks"], "no-examined-changes", "{saved}");
}

#[test]
#[allow(non_snake_case)]
fn cli_pre_push_default_setting_is_as_before__slow() {
    let fixture = Fixture::new("");
    fixture.git(&["checkout", "-b", "feature"]);
    fixture.write("src/pkg/mod.py", "def value():\n    return 2\n");
    fixture.commit("change");
    let output = fixture.push_ok(&["origin", "feature"]);
    assert!(output.contains(NOTHING_UNCOMMITTED), "{output}");
    assert!(!output.contains("[Ledgerful]"), "{output}");
    assert!(!output.contains("Compared with"), "{output}");
    assert_eq!(fixture.pytest_runs(), 0, "{output}");

    // With and without the variable the output is the same, ref lines or not.
    let verify = |remote: Option<&str>| {
        let mut command = fixture.command(env!("CARGO_BIN_EXE_ledgerful"), &fixture.root);
        command
            .args(["verify", "--scope", "fast"])
            .stdin(Stdio::null());
        if let Some(remote) = remote {
            command.env("LEDGERFUL_PRE_PUSH", remote);
        }
        let out = command.output().expect("spawn ledgerful");
        assert!(out.status.success(), "{}", combined(&out));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    assert_eq!(verify(Some("origin")), verify(None));
}

#[test]
#[allow(non_snake_case)]
fn cli_pre_push_v2_hook_is_refreshed_and_then_checks_commits__slow() {
    let fixture = Fixture::new(COMMITTED);
    fixture.write_hook(
        "\
# ledgerful-verify-gate:v2 fast scoped verification (pre-push only)
if command -v ledgerful &>/dev/null; then
    if ! ledgerful verify --scope fast; then
        echo \"[Ledgerful] Push blocked by verification failure.\"
        echo \"[Ledgerful] Fix the issues or bypass with: git push --no-verify\"
        exit 1
    fi
fi
",
    );
    // The health report that follows the refresh decides the exit code, and its
    // tool checks are not part of this test: only the hook is read.
    fixture
        .command(env!("CARGO_BIN_EXE_ledgerful"), &fixture.root)
        .args(["doctor", "--apply-hook-refresh"])
        .output()
        .expect("spawn ledgerful");
    let _ = fs::remove_file(&fixture.log);
    let hook = fs::read_to_string(fixture.root.join(".git/hooks/pre-push")).expect("hook");
    assert!(
        hook.contains("LEDGERFUL_PRE_PUSH=\"$1\" ledgerful verify --scope fast"),
        "{hook}"
    );

    fixture.git(&["checkout", "-b", "feature"]);
    fixture.write("src/pkg/mod.py", "def value():\n    return 2\n");
    fixture.commit("change");
    let output = fixture.push_ok(&["origin", "feature"]);
    assert!(output.contains("Compared with origin/main"), "{output}");
    assert_eq!(fixture.pytest_runs(), 1, "{output}");
}
