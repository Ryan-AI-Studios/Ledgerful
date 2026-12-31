//! The blocks that `init` writes into hooks, run by a shell that is not bash.

use std::fs;
use std::path::{Path, PathBuf};

use crate::common::{run_cli_isolated_env, setup_git_repo};

#[cfg(unix)]
const HOOKS: [&str; 5] = [
    "pre-commit",
    "pre-push",
    "commit-msg",
    "post-commit",
    "post-merge",
];

fn init(dir: &Path) -> (String, String) {
    let (stdout, stderr, code) =
        run_cli_isolated_env(dir, &["init"], &[("LEDGERFUL_NON_INTERACTIVE", "1")]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    (stdout, stderr)
}

fn hooks_dir(dir: &Path) -> PathBuf {
    dir.join(".git").join("hooks")
}

#[test]
fn init_leaves_hooks_that_are_no_shell_script_as_they_are() {
    let tmp = tempfile::tempdir().unwrap();
    setup_git_repo(tmp.path());
    let hooks = hooks_dir(tmp.path());
    fs::create_dir_all(&hooks).unwrap();
    let python: &[u8] = b"#!/usr/bin/env python3\nprint('user')\n";
    let not_text: &[u8] = b"#!/bin/sh\n# caf\xe9\n";
    let own = [
        ("pre-commit", python),
        ("pre-push", python),
        ("commit-msg", not_text),
    ];
    for (name, content) in own {
        fs::write(hooks.join(name), content).unwrap();
    }

    let (stdout, stderr) = init(tmp.path());

    for (name, content) in own {
        assert_eq!(fs::read(hooks.join(name)).unwrap(), content, "{name}");
        let warning = format!("Warning: {name} hook:");
        assert_eq!(stderr.matches(&warning).count(), 1, "{stderr}");
    }
    // The one warning of pre-push names both of its blocks.
    assert!(stderr.contains("# ledgerful-verify-gate:"), "{stderr}");
    assert!(
        stdout.contains("Installed Ledgerful ledger gate hooks: post-commit, post-merge."),
        "{stdout}"
    );
}

/// `/bin/sh` is dash on Debian and Ubuntu. `PATH` holds `bin` and nothing else.
#[cfg(unix)]
fn run_hook(repo: &Path, name: &str, bin: &Path) -> std::process::Output {
    std::process::Command::new("/bin/sh")
        .arg(hooks_dir(repo).join(name))
        .arg("message")
        .current_dir(repo)
        .env_clear()
        .env("PATH", bin)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run sh")
}

#[cfg(unix)]
fn stand_in(bin: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = bin.join("ledgerful");
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn installed_hooks_run_under_sh() {
    for existing in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let bin = tmp.path().join("bin");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&bin).unwrap();
        setup_git_repo(&repo);
        if existing {
            fs::create_dir_all(hooks_dir(&repo)).unwrap();
            for name in HOOKS {
                fs::write(hooks_dir(&repo).join(name), "#!/bin/sh\necho user\n").unwrap();
            }
        }
        init(&repo);

        for name in HOOKS {
            let output = run_hook(&repo, name, &bin);
            assert!(output.status.success(), "{name}: {output:?}");
        }

        stand_in(&bin, "#!/bin/sh\nexit 1\n");
        for name in ["pre-commit", "pre-push"] {
            let output = run_hook(&repo, name, &bin);
            assert_eq!(output.status.code(), Some(1), "{name}: {output:?}");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(stdout.contains("Blocked by ledger state."), "{stdout}");
        }

        // Only the verify block fails now.
        stand_in(&bin, "#!/bin/sh\n[ \"$1\" != verify ]\n");
        let output = run_hook(&repo, "pre-push", &bin);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("Push blocked by verification"), "{stdout}");
    }
}

/// 0874: the steps for open work follow exit 1 only, which an older binary
/// also ends with.
#[cfg(unix)]
#[test]
fn ledger_gate_names_the_steps_for_exit_1_only() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let bin = tmp.path().join("bin");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&bin).unwrap();
    setup_git_repo(&repo);
    init(&repo);

    for (code, steps) in [(1, true), (3, false)] {
        // The stand-in also shows that the hook told it who is asking.
        stand_in(
            &bin,
            &format!("#!/bin/sh\n[ \"$LEDGERFUL_LEDGER_GATE\" = 1 ] || exit 9\nexit {code}\n"),
        );
        let output = run_hook(&repo, "pre-commit", &bin);
        assert_eq!(output.status.code(), Some(1), "{code}: {output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        for text in ["ledger reconcile --all", "--no-verify"] {
            assert_eq!(stdout.contains(text), steps, "{code} {text}: {stdout}");
        }
        assert!(stdout.contains("Blocked"), "{stdout}");
    }
}
