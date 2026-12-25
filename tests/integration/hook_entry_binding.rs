//! Track 0777: every commit keeps its own ledger entry. These tests run real
//! `git` with the hooks that `ledgerful init` installs.

use crate::hook_post_merge::Repo;
use std::fs;

const ROLLBACK: &str = "Transaction Rolled Back";

/// Summaries of the entries, without those that record a rollback.
fn recorded(repo: &Repo) -> Vec<String> {
    repo.entries()
        .into_iter()
        .map(|entry| entry.summary)
        .filter(|summary| summary != ROLLBACK)
        .collect()
}

fn named(repo: &Repo, summary: &str) -> usize {
    recorded(repo).iter().filter(|s| *s == summary).count()
}

fn rollbacks(repo: &Repo) -> usize {
    repo.count() - recorded(repo).len()
}

fn stage(repo: &Repo, name: &str) {
    repo.write(&repo.root, &format!("src/{name}.rs"), "pub fn f() {}\n");
    repo.git(&["add", "-A"]);
}

fn commit(repo: &Repo, name: &str) {
    stage(repo, name);
    repo.git(&["commit", "-q", "-m", &format!("feat: {name}")]);
}

/// A commit through an editor, as `git commit` without `-m`.
fn commit_in_editor(repo: &Repo, name: &str, body: &str) {
    stage(repo, name);
    let message = repo.tmp.path().join("message");
    fs::write(&message, format!("feat: {name}\n\n{body}\n")).unwrap();
    let output = repo
        .command("git", &repo.root)
        .env("GIT_EDITOR", "true")
        .args(["commit", "-q", "-e", "-F", message.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Signing fails after `commit-msg` has run.
fn commit_that_fails_to_sign(repo: &Repo, name: &str, subject: &str) {
    repo.git(&["config", "gpg.program", "ledgerful-no-such-program"]);
    stage(repo, name);
    let output = repo.try_git(&["commit", "-q", "-S", "-m", subject]);
    assert!(!output.status.success(), "the commit must fail");
    assert!(repo.sidecar().exists(), "commit-msg ran before the failure");
}

/// The next commits run without `post-commit`, as if it had been killed.
fn without_post_commit(repo: &Repo, action: impl FnOnce()) {
    let off = repo.hook("post-commit.off");
    fs::rename(repo.hook("post-commit"), &off).unwrap();
    action();
    fs::rename(&off, repo.hook("post-commit")).unwrap();
}

/// What `commit-msg` was handed for the last commit.
fn keep_the_hook_message(repo: &Repo) {
    repo.append_to_hook("commit-msg", "cp \"$1\" .ledgerful/state/seen_message");
}

fn hook_message(repo: &Repo) -> String {
    fs::read_to_string(repo.root.join(".ledgerful/state/seen_message")).unwrap()
}

#[test]
#[allow(non_snake_case)]
fn verbose_editor_commits_are_recorded__slow() {
    let repo = Repo::new(&[]);
    repo.git(&["config", "commit.verbose", "true"]);
    keep_the_hook_message(&repo);
    for name in ["one", "two"] {
        let before = repo.count();
        commit_in_editor(&repo, name, "body");
        let seen = hook_message(&repo);
        assert!(seen.contains(">8") && seen.contains("diff --git"), "{seen}");
        repo.assert_one_more(before, name);
        let entry = repo.entry(&format!("feat: {name}"));
        for foreign in ["diff --git", "Please enter", "# "] {
            assert!(!entry.reason.contains(foreign), "{}", entry.reason);
        }
        assert!(entry.reason.contains("body"), "{}", entry.reason);
    }
}

/// Git keeps such lines when it opens no editor, so the reason has them too.
#[test]
#[allow(non_snake_case)]
fn comment_like_lines_of_a_message_stay_in_the_reason__slow() {
    let repo = Repo::new(&[]);
    stage(&repo, "one");
    let body = "# Closes #12\n#\n# Notes";
    repo.git(&["commit", "-q", "-m", "feat: one", "-m", body]);
    repo.assert_clean();
    let stored = repo.git(&["log", "-1", "--format=%B"]);
    assert!(stored.contains(body), "{stored}");
    let entry = repo.entry("feat: one");
    assert!(entry.reason.contains(body), "{}", entry.reason);
}

/// A person can set the value that Git uses for "no editor". The diff that
/// `commit.verbose` adds must not get into the entry then either.
#[test]
#[allow(non_snake_case)]
fn a_diff_never_gets_into_the_reason_when_the_editor_is_a_colon__slow() {
    let repo = Repo::new(&[]);
    repo.git(&["config", "commit.verbose", "true"]);
    keep_the_hook_message(&repo);
    stage(&repo, "one");
    let message = repo.tmp.path().join("message");
    fs::write(&message, "feat: one\n\nwhy one\n").unwrap();
    let output = repo
        .command("git", &repo.root)
        .env("GIT_EDITOR", ":")
        .args(["commit", "-q", "-e", "-F", message.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let seen = fs::read_to_string(repo.root.join(".ledgerful/state/seen_message")).unwrap();
    assert!(
        seen.contains("diff --git"),
        "the hook gets the diff: {seen}"
    );
    repo.assert_clean();
    assert_eq!(repo.entry("feat: one").reason, "why one");
}

#[test]
#[allow(non_snake_case)]
fn commits_with_another_comment_character_are_recorded__slow() {
    let repo = Repo::new(&[]);
    repo.git(&["config", "core.commentChar", ";"]);
    keep_the_hook_message(&repo);
    for name in ["one", "two"] {
        let before = repo.count();
        commit_in_editor(&repo, name, "; a comment\nbody");
        let seen = hook_message(&repo);
        assert!(seen.contains("; a comment"), "{seen}");
        let stored = repo.git(&["log", "-1", "--format=%B"]);
        assert!(!stored.contains("a comment"), "{stored}");
        repo.assert_one_more(before, name);
        repo.entry(&format!("feat: {name}"));
    }
}

#[test]
#[allow(non_snake_case)]
fn a_commit_without_post_commit_is_recorded_by_the_next_one__slow() {
    let repo = Repo::new(&[]);
    let before = repo.count();
    without_post_commit(&repo, || commit(&repo, "one"));
    assert_eq!(repo.pending(), 1, "the entry is not finished");
    assert_eq!(repo.count(), before);

    commit(&repo, "two");
    repo.assert_clean();
    commit(&repo, "three");
    repo.assert_clean();
    for subject in ["feat: one", "feat: two", "feat: three"] {
        assert_eq!(named(&repo, subject), 1, "{subject}");
    }
    assert_eq!(repo.count(), before + 3);
}

/// The sidecar can outlive its row: a person rolled the row back, or
/// `post-commit` was killed after it had recorded it.
#[test]
#[allow(non_snake_case)]
fn a_sidecar_of_a_closed_row_does_not_stop_later_entries__slow() {
    for action in ["rollback", "recorded"] {
        let repo = Repo::new(&[]);
        without_post_commit(&repo, || commit(&repo, "one"));
        let left = fs::read(repo.sidecar()).unwrap();
        if action == "rollback" {
            let sidecar: serde_json::Value = serde_json::from_slice(&left).unwrap();
            let tx = sidecar["tx_id"].as_str().unwrap();
            repo.ledgerful(&["ledger", "rollback", tx, "--reason", "by hand"]);
        } else {
            repo.ledgerful(&["ledger", "recover-orphan", "--promote"]);
        }
        fs::write(repo.sidecar(), &left).unwrap();
        assert_eq!(repo.pending(), 0, "{action}");

        // The amend has the message of the sidecar.
        stage(&repo, "more");
        repo.git(&["commit", "-q", "--amend", "--no-edit"]);
        repo.assert_clean();
        for name in ["two", "three"] {
            commit(&repo, name);
            repo.assert_clean();
            assert_eq!(named(&repo, &format!("feat: {name}")), 1, "{action}");
        }
        // The amend has an entry of its own.
        let one = 1 + usize::from(action == "recorded");
        assert_eq!(named(&repo, "feat: one"), one, "{action}");
    }
}

/// `COMMIT_EDITMSG` still holds the message of the commit before the merge.
#[test]
#[allow(non_snake_case)]
fn a_merge_after_a_commit_without_post_commit_has_its_own_entry__slow() {
    let repo = Repo::new(&[]);
    let before = repo.count();
    without_post_commit(&repo, || commit(&repo, "one"));
    repo.git(&["merge", "--no-edit", "side"]);
    repo.assert_clean();
    assert_eq!(named(&repo, "feat: one"), 1);
    repo.entry("Merge branch");
    assert_eq!(repo.count(), before + 2);
}

#[test]
#[allow(non_snake_case)]
fn a_failed_commit_does_not_name_a_later_one__slow() {
    let repo = Repo::new(&[]);
    commit_that_fails_to_sign(&repo, "lost", "feat: never made");
    assert_eq!(repo.pending(), 1);

    repo.git(&["commit", "-q", "--no-verify", "-m", "feat: other"]);
    repo.assert_clean();
    assert_eq!(rollbacks(&repo), 1);

    let before = recorded(&repo).len();
    commit(&repo, "after");
    repo.assert_clean();
    assert_eq!(recorded(&repo).len(), before + 1);
    assert_eq!(named(&repo, "feat: after"), 1);
    assert_eq!(named(&repo, "feat: never made"), 0);
}

/// HEAD has the message of the commit that failed, but was there before it.
#[test]
#[allow(non_snake_case)]
fn a_failed_commit_with_the_message_of_head_is_not_recorded__slow() {
    let repo = Repo::new(&[]);
    let before = recorded(&repo).len();
    commit(&repo, "same");
    commit_that_fails_to_sign(&repo, "lost", "feat: same");
    assert_eq!(repo.pending(), 1);

    commit(&repo, "next");
    repo.assert_clean();
    assert_eq!(named(&repo, "feat: same"), 1);
    assert_eq!(named(&repo, "feat: next"), 1);
    assert_eq!(recorded(&repo).len(), before + 2);
    assert_eq!(rollbacks(&repo), 1);
}

#[test]
#[allow(non_snake_case)]
fn a_failed_commit_leaves_a_persons_transaction_alone__slow() {
    let repo = Repo::new(&[]);
    repo.ledgerful(&[
        "ledger",
        "start",
        "--category",
        "FEATURE",
        "--message",
        "my own work",
        "src/mine.rs",
    ]);

    // post-commit finds another commit: the row stays open.
    commit_that_fails_to_sign(&repo, "lost", "feat: never made");
    repo.git(&["commit", "-q", "--no-verify", "-m", "feat: other"]);
    assert!(!repo.sidecar().exists());
    assert_eq!(repo.pending(), 1);

    // commit-msg finds a stale sidecar: the row is still there to be linked,
    // as the single open transaction is by any commit.
    commit_that_fails_to_sign(&repo, "lost_again", "feat: never made either");
    commit(&repo, "after");
    repo.assert_clean();
    assert_eq!(named(&repo, "my own work"), 1);
    assert_eq!(rollbacks(&repo), 0);
}

#[test]
#[allow(non_snake_case)]
fn a_hook_row_without_a_sidecar_is_not_linked__slow() {
    let repo = Repo::new(&[]);
    let before = recorded(&repo).len();
    // Versions before this one could leave a row like this.
    without_post_commit(&repo, || commit(&repo, "one"));
    fs::remove_file(repo.sidecar()).unwrap();
    assert_eq!(repo.pending(), 1);

    // The same file: the old row would be in the way of the new one.
    repo.write(&repo.root, "src/one.rs", "pub fn g() {}\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "feat: two"]);
    repo.assert_clean();
    assert_eq!(named(&repo, "feat: one"), 0);
    assert_eq!(named(&repo, "feat: two"), 1);
    assert_eq!(recorded(&repo).len(), before + 1);
    assert_eq!(rollbacks(&repo), 1);
}

#[test]
#[allow(non_snake_case)]
fn a_promote_failed_orphan_says_that_the_commit_gets_no_entry__slow() {
    let repo = Repo::new(&[]);
    without_post_commit(&repo, || commit(&repo, "one"));
    let mut sidecar: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(repo.sidecar()).unwrap()).unwrap();
    sidecar["promote_failed"] = true.into();
    fs::write(repo.sidecar(), sidecar.to_string()).unwrap();
    let orphan = fs::read(repo.sidecar()).unwrap();
    let before = repo.count();

    stage(&repo, "two");
    let output = repo.git(&["commit", "-q", "-m", "feat: two"]);
    assert!(output.contains("gets no ledger entry"), "{output}");
    assert_eq!(fs::read(repo.sidecar()).unwrap(), orphan);
    assert_eq!(repo.count(), before);
    assert_eq!(repo.pending(), 1);
}
