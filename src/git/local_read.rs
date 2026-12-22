//! Reads that need no `git` process: the author name and the message of `HEAD`.
//!
//! Starting `git` costs 40 to 80 ms on Windows, and a commit asks three times
//! for these values. Each reader answers only when its answer is what `git`
//! would print, and starts `git` otherwise.

use crate::git::{git_command_with_policy, repo::open_repo};
use crate::platform::process_policy::{ProcessPolicy, check_policy};
use std::path::Path;

/// `user.name`, or `user.email` when no name is set. Everything that signs a
/// ledger entry or stores it must use this one function: the author is part of
/// what is signed.
pub fn config_author(repo_root: &Path, policy: &ProcessPolicy) -> Option<String> {
    let repo = may_read_directly(policy)
        .then(|| open_repo(repo_root).ok())
        .flatten();
    let read = |key: &str| {
        let value = repo
            .as_ref()
            .and_then(|repo| repo.config_snapshot().string(key))
            .and_then(|value| text(&value));
        value.or_else(|| text(&git_output(repo_root, policy, &["config", key])?))
    };
    read("user.name").or_else(|| read("user.email"))
}

/// The whole message of the `HEAD` commit. Compare it only after
/// [`crate::util::text::clean_commit_msg`]: blank lines at its ends can differ
/// from what `git log --format=%B` prints.
pub fn head_message(repo_root: &Path, policy: &ProcessPolicy) -> Option<String> {
    may_read_directly(policy)
        .then(|| read_head_message(repo_root))
        .flatten()
        .or_else(|| {
            let output = git_output(repo_root, policy, &["log", "-1", "--format=%B"])?;
            Some(String::from_utf8_lossy(&output).into_owned())
        })
}

/// `None` when `git log` would convert the message to another encoding.
fn read_head_message(repo_root: &Path) -> Option<String> {
    let repo = open_repo(repo_root).ok()?;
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

/// Internal `git` calls drop configuration that the environment adds, and can
/// be sent to another program or denied. The direct read knows none of that.
fn may_read_directly(policy: &ProcessPolicy) -> bool {
    check_policy("git", policy).is_ok()
        && ["GIT_BINARY", "GIT_CONFIG_COUNT", "GIT_CONFIG_PARAMETERS"]
            .into_iter()
            .all(|key| std::env::var_os(key).is_none())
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

        // The last value wins, also one from a file included after it.
        std::fs::write(root.join("more.cfg"), "[user]\n\tname = Included\n").unwrap();
        git(
            root,
            &["config", "includeIf.onbranch:**.path", "../more.cfg"],
        );
        same("Included");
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
            let read = read_head_message(root).unwrap();
            assert_eq!(clean_commit_msg(&read), clean_commit_msg(&expected));
        }
    }

    #[test]
    fn a_message_in_another_encoding_is_left_to_git() {
        let dir = repo();
        let root = dir.path();
        git(root, &["config", "i18n.commitEncoding", "ISO-8859-1"]);
        git(root, &["commit", "--quiet", "--allow-empty", "-m", "plain"]);
        assert_eq!(read_head_message(root), None);
        git(root, &["config", "--unset", "i18n.commitEncoding"]);
        // The commit itself still names its encoding.
        assert_eq!(read_head_message(root), None);
        let message = head_message(root, &ProcessPolicy::default()).unwrap();
        assert_eq!(message.trim(), "plain");
    }
}
