//! Reads that need no `git` process: the author name and the message of `HEAD`.
//!
//! Starting `git` costs 40 to 80 ms on Windows, and a commit asks three times
//! for these values. The readers start `git` themselves wherever the library is
//! known to answer differently.

use crate::git::{git_command_with_policy, repo::open_repo};
use crate::platform::process_policy::{ProcessPolicy, check_policy};
use gix::Repository;
use std::ffi::OsString;
use std::path::Path;

/// `user.name`, or `user.email` when no name is set. Everything that signs a
/// ledger entry or stores it must use this one function: the author is part of
/// what is signed.
pub fn config_author(repo_root: &Path, policy: &ProcessPolicy) -> Option<String> {
    let repo = open_for_reading(repo_root, policy).filter(config_is_read_like_git);
    let read = |key: &str| {
        let value = repo
            .as_ref()
            .and_then(|repo| repo.config_snapshot().string(key))
            .and_then(|value| text(&value));
        value.or_else(|| text(&git_output(repo_root, policy, &["config", key])?))
    };
    read("user.name").or_else(|| read("user.email"))
}

/// The comment string of commit messages: `core.commentString`, else
/// `core.commentChar`, else `#`. `auto` is not worked out and reads as `#`.
pub fn comment_string(repo_root: &Path, policy: &ProcessPolicy) -> String {
    let value = match open_for_reading(repo_root, policy).filter(config_is_read_like_git) {
        Some(repo) => configured_comment(&repo),
        // One `git` call: the keys are normally not set.
        None => git_output(
            repo_root,
            policy,
            &["config", "--get-regexp", r"^core\.comment(char|string)$"],
        )
        .and_then(|output| last_value(&output)),
    };
    value
        .filter(|value| value != "auto")
        .unwrap_or_else(|| "#".to_string())
}

fn configured_comment(repo: &Repository) -> Option<String> {
    let config = repo.config_snapshot();
    ["core.commentString", "core.commentChar"]
        .into_iter()
        .find_map(|key| config.string(key).and_then(|value| text(&value)))
}

/// The value on the last line of `git config --get-regexp`, which wins in Git.
fn last_value(output: &[u8]) -> Option<String> {
    let output = String::from_utf8_lossy(output);
    let (_, value) = output.lines().last()?.split_once(' ')?;
    text(value.as_bytes())
}

/// The whole message of the `HEAD` commit. Compare it only after
/// [`crate::util::text::clean_commit_msg`]: blank lines at its ends can differ
/// from what `git log --format=%B` prints.
pub fn head_message(repo_root: &Path, policy: &ProcessPolicy) -> Option<String> {
    open_for_reading(repo_root, policy)
        .and_then(|repo| read_head_message(&repo))
        .or_else(|| {
            let output = git_output(repo_root, policy, &["log", "-1", "--format=%B"])?;
            Some(String::from_utf8_lossy(&output).into_owned())
        })
}

/// `None` when `git log` would convert the message to another encoding.
fn read_head_message(repo: &Repository) -> Option<String> {
    let config = repo.config_snapshot();
    if ["i18n.logOutputEncoding", "i18n.commitEncoding"]
        .into_iter()
        .any(|key| config.string(key).is_some())
    {
        return None;
    }
    let commit = repo.head_commit().ok()?;
    let commit = commit.decode().ok()?;
    if commit.encoding.is_some() {
        return None;
    }
    Some(String::from_utf8_lossy(commit.message).into_owned())
}

/// `None` when `git` is denied, or when the environment sends an internal `git`
/// call to another program, configuration or repository.
fn open_for_reading(repo_root: &Path, policy: &ProcessPolicy) -> Option<Repository> {
    let variable = |key: &str| std::env::var_os(key);
    if check_policy("git", policy).is_err() || !environment_is_plain(variable) {
        return None;
    }
    let repo = open_repo(repo_root).ok()?;
    let same_repository = match variable("GIT_DIR") {
        Some(git_dir) => {
            let git_dir = std::fs::canonicalize(git_dir).ok()?;
            git_dir == std::fs::canonicalize(repo.git_dir()).ok()?
        }
        None => true,
    };
    same_repository.then_some(repo)
}

/// The library reads configuration from the environment that internal `git`
/// calls drop, and does not know `GIT_CONFIG`. On Windows it finds the home
/// folder in another way than `git` when `HOME` is not set.
fn environment_is_plain(variable: impl Fn(&str) -> Option<OsString>) -> bool {
    [
        "GIT_BINARY",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
    ]
    .into_iter()
    .all(|key| variable(key).is_none())
        && (!cfg!(windows) || variable("HOME").is_some())
}

/// False when the configuration includes other files: `git` and the library
/// disagree about conditions in a linked worktree, about several files in one
/// section and about the case of the section name. Also false for a repository
/// of another user, whose values `git` ignores.
fn config_is_read_like_git(repo: &Repository) -> bool {
    let snapshot = repo.config_snapshot();
    let includes_files = ["include", "includeIf"].into_iter().any(|name| {
        snapshot
            .plumbing()
            .sections_by_name(name)
            .is_some_and(|mut sections| sections.next().is_some())
    });
    !includes_files && repo.git_dir_trust() == gix::sec::Trust::Full
}

fn git_output(repo_root: &Path, policy: &ProcessPolicy, args: &[&str]) -> Option<Vec<u8>> {
    let output = git_command_with_policy(policy)
        .ok()?
        .args(args)
        .current_dir(repo_root)
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

fn text(value: &[u8]) -> Option<String> {
    let value = String::from_utf8_lossy(value).trim().to_string();
    (!value.is_empty()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::text::clean_commit_msg;

    fn git(root: &Path, args: &[&str]) {
        let output = git_command_with_policy(&ProcessPolicy::default())
            .unwrap()
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "--quiet"]);
        git(dir.path(), &["config", "user.name", "Local Name"]);
        git(
            dir.path(),
            &["config", "user.email", "local@example.invalid"],
        );
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        dir
    }

    /// What the direct read gives, without the fallback to `git`.
    fn direct(root: &Path, key: &str) -> Option<String> {
        text(&open_repo(root).unwrap().config_snapshot().string(key)?)
    }

    fn from_git(root: &Path, args: &[&str]) -> String {
        String::from_utf8(git_output(root, &ProcessPolicy::default(), args).unwrap()).unwrap()
    }

    #[test]
    fn the_author_is_the_one_git_reports() {
        let dir = repo();
        let root = dir.path();
        let same = |name: &str| {
            assert_eq!(direct(root, "user.name").as_deref(), Some(name));
            assert_eq!(from_git(root, &["config", "user.name"]).trim(), name);
            assert_eq!(
                config_author(root, &ProcessPolicy::default()).as_deref(),
                Some(name)
            );
        };
        same("Local Name");

        git(root, &["config", "user.name", "  Zoë \"Z\" # Müller "]);
        same("Zoë \"Z\" # Müller");
    }

    #[test]
    fn a_name_from_an_included_file_is_the_one_git_reports() {
        for section in [
            "[include]\n\tpath = ../one.cfg\n\tpath = ../two.cfg\n",
            "[Include]\n\tpath = ../two.cfg\n",
            "[includeif \"onbranch:**\"]\n\tpath = ../two.cfg\n",
        ] {
            let dir = repo();
            let root = dir.path();
            for name in ["one", "two"] {
                let file = root.join(format!("{name}.cfg"));
                std::fs::write(file, format!("[user]\n\tname = {name}\n")).unwrap();
            }
            let config = root.join(".git/config");
            let local = std::fs::read_to_string(&config).unwrap();
            std::fs::write(&config, format!("{local}{section}")).unwrap();
            assert_eq!(from_git(root, &["config", "user.name"]).trim(), "two");
            assert_eq!(
                config_author(root, &ProcessPolicy::default()).as_deref(),
                Some("two"),
                "{section}"
            );
        }
    }

    #[test]
    fn the_email_stands_in_for_a_missing_name() {
        let dir = repo();
        git(dir.path(), &["config", "user.name", ""]);
        assert_eq!(
            config_author(dir.path(), &ProcessPolicy::default()).as_deref(),
            Some("local@example.invalid")
        );
    }

    #[test]
    fn a_name_for_one_worktree_is_the_one_git_reports() {
        let dir = repo();
        let main = dir.path().join("main");
        let linked = dir.path().join("linked");
        std::fs::create_dir(&main).unwrap();
        git(&main, &["init", "--quiet"]);
        git(&main, &["config", "user.name", "Base Name"]);
        git(&main, &["config", "user.email", "main@example.invalid"]);
        git(&main, &["commit", "--quiet", "--allow-empty", "-m", "x"]);
        git(&main, &["worktree", "add", "--quiet", "../linked"]);
        std::fs::write(main.join("main.cfg"), "[user]\n\tname = Main Name\n").unwrap();
        git(
            &main,
            &[
                "config",
                "includeIf.gitdir:**/main/.git.path",
                "../main.cfg",
            ],
        );
        for (root, name) in [(&main, "Main Name"), (&linked, "Base Name")] {
            assert_eq!(from_git(root, &["config", "user.name"]).trim(), name);
            assert_eq!(
                config_author(root, &ProcessPolicy::default()).as_deref(),
                Some(name)
            );
        }
    }

    #[test]
    fn a_changed_environment_is_left_to_git() {
        let plain = |key: &str| (key == "HOME").then(|| OsString::from("home"));
        assert!(environment_is_plain(plain));
        for changed in [
            "GIT_BINARY",
            "GIT_CONFIG",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_PARAMETERS",
        ] {
            let variable =
                |key: &str| plain(key).or_else(|| (key == changed).then(|| OsString::from("1")));
            assert!(!environment_is_plain(variable), "{changed}");
        }
        assert_eq!(environment_is_plain(|_| None), !cfg!(windows));
    }

    #[test]
    fn the_comment_string_is_the_configured_one() {
        let dir = repo();
        let root = dir.path();
        let read = || comment_string(root, &ProcessPolicy::default());
        git(root, &["config", "core.commentChar", "auto"]);
        assert_eq!(read(), "#");
        git(root, &["config", "core.commentChar", ";"]);
        assert_eq!(read(), ";");
        git(root, &["config", "core.commentString", "//"]);
        assert_eq!(read(), "//");
        let output = git_output(
            root,
            &ProcessPolicy::default(),
            &["config", "--get-regexp", r"^core\.comment(char|string)$"],
        )
        .unwrap();
        assert_eq!(last_value(&output).as_deref(), Some("//"));
    }

    #[test]
    fn a_denied_git_gives_no_author_and_no_message() {
        let dir = repo();
        git(
            dir.path(),
            &["commit", "--quiet", "--allow-empty", "-m", "x"],
        );
        let policy = ProcessPolicy {
            denied_commands: vec!["git".to_string()],
            ..ProcessPolicy::default()
        };
        assert_eq!(config_author(dir.path(), &policy), None);
        assert_eq!(head_message(dir.path(), &policy), None);
    }

    #[test]
    fn the_head_message_is_the_one_git_reports() {
        let dir = repo();
        let root = dir.path();
        assert_eq!(head_message(root, &ProcessPolicy::default()), None);
        for message in [
            "one line",
            "subject\n\nbody with Zoë\n\n\nand a trailer\n\nCo-Authored-By: A <a@example.invalid>\n",
            "\n\n  indented subject  \n\n# kept by verbatim\n\n",
        ] {
            git(
                root,
                &[
                    "commit",
                    "--quiet",
                    "--allow-empty",
                    "--cleanup=verbatim",
                    "-m",
                    message,
                ],
            );
            let expected = from_git(root, &["log", "-1", "--format=%B"]);
            let read = read_head_message(&open_repo(root).unwrap())
                .expect("this test needs a Git configuration without i18n encodings");
            assert_eq!(clean_commit_msg(&read), clean_commit_msg(&expected));
        }
    }

    #[test]
    fn a_message_in_another_encoding_is_left_to_git() {
        let dir = repo();
        let root = dir.path();
        git(root, &["config", "i18n.commitEncoding", "ISO-8859-1"]);
        git(root, &["commit", "--quiet", "--allow-empty", "-m", "plain"]);
        assert_eq!(read_head_message(&open_repo(root).unwrap()), None);
        git(root, &["config", "--unset", "i18n.commitEncoding"]);
        // The commit itself still names its encoding.
        assert_eq!(read_head_message(&open_repo(root).unwrap()), None);
        let message = head_message(root, &ProcessPolicy::default()).unwrap();
        assert_eq!(message.trim(), "plain");
    }
}
