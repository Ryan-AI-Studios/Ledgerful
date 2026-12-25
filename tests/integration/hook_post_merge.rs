//! Track 0726: which hook Git runs on a merge. These tests run real `git` with
//! the hooks that `ledgerful init` installs.

use crate::common::isolate_cli_env;
use camino::Utf8Path;
use ledgerful::ledger::db::LedgerDb;
use ledgerful::ledger::types::LedgerEntry;
use ledgerful::state::layout::Layout;
use ledgerful::state::storage::StorageManager;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const MARKER: &str = "# ledgerful-post-merge-gate";
const MISSING: &str = "post-merge:post-merge-gate (missing)";

pub(crate) struct Repo {
    pub(crate) tmp: TempDir,
    home: PathBuf,
    pub(crate) root: PathBuf,
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

impl Repo {
    /// `main` and `side` have diverged; `init` ran on `main`.
    pub(crate) fn new(init_args: &[&str]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let root = tmp.path().join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&root).unwrap();
        fs::write(
            home.join("gitconfig"),
            "[user]\n\tname = Test User\n\temail = test@test.com\n\
             [init]\n\tdefaultBranch = main\n[core]\n\tautocrlf = false\n",
        )
        .unwrap();
        let repo = Self { tmp, home, root };
        repo.git(&["init", "-q"]);
        fs::write(repo.root.join(".gitignore"), ".ledgerful/\n").unwrap();
        repo.commit("src/base.rs", "pub fn base() {}\n", "feat: base");
        repo.branch("side", "src/side.rs", "pub fn side() {}\n");
        repo.commit("src/main_only.rs", "pub fn main_only() {}\n", "feat: main");

        let mut args = vec!["init"];
        args.extend_from_slice(init_args);
        repo.ledgerful(&args);
        let hook = fs::read_to_string(repo.hook("post-merge")).unwrap();
        assert!(hook.contains(MARKER), "{hook}");
        repo
    }

    /// An isolated child whose `PATH` finds the binary under test first, so
    /// that the hooks' `command -v ledgerful` cannot pass without it.
    pub(crate) fn command(&self, program: &str, dir: &Path) -> Command {
        let bin = Path::new(env!("CARGO_BIN_EXE_ledgerful"))
            .parent()
            .unwrap()
            .to_path_buf();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path =
            std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap();
        let mut command = Command::new(program);
        isolate_cli_env(&mut command, &self.home);
        command
            .current_dir(dir)
            .env("PATH", path)
            .env("GIT_CONFIG_GLOBAL", self.home.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LEDGERFUL_NON_INTERACTIVE", "1")
            .env("LEDGERFUL_NO_NETWORK", "1");
        command
    }

    pub(crate) fn try_git_in(&self, dir: &Path, args: &[&str]) -> Output {
        self.command("git", dir).args(args).output().unwrap()
    }

    pub(crate) fn try_git(&self, args: &[&str]) -> Output {
        self.try_git_in(&self.root, args)
    }

    pub(crate) fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        let output = self.try_git_in(dir, args);
        assert!(output.status.success(), "git {args:?}: {}", text(&output));
        text(&output)
    }

    pub(crate) fn git(&self, args: &[&str]) -> String {
        self.git_in(&self.root, args)
    }

    pub(crate) fn ledgerful(&self, args: &[&str]) -> String {
        let output = self
            .command(env!("CARGO_BIN_EXE_ledgerful"), &self.root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "ledgerful {args:?}: {}",
            text(&output)
        );
        text(&output)
    }

    /// Plain `doctor` may exit 1 on a finding that these tests do not cover.
    pub(crate) fn doctor(&self, args: &[&str]) -> String {
        let output = self
            .command(env!("CARGO_BIN_EXE_ledgerful"), &self.root)
            .arg("doctor")
            .args(args)
            .output()
            .unwrap();
        text(&output)
    }

    pub(crate) fn write(&self, dir: &Path, file: &str, content: &str) {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    pub(crate) fn commit_in(&self, dir: &Path, file: &str, content: &str, message: &str) {
        self.write(dir, file, content);
        self.git_in(dir, &["add", "-A"]);
        self.git_in(dir, &["commit", "-q", "-m", message]);
    }

    pub(crate) fn commit(&self, file: &str, content: &str, message: &str) {
        self.commit_in(&self.root, file, content, message);
    }

    /// A branch from the current one with one commit; returns to `main`.
    pub(crate) fn branch(&self, name: &str, file: &str, content: &str) {
        self.git(&["checkout", "-q", "-b", name]);
        self.commit(file, content, &format!("feat: {name}"));
        self.git(&["checkout", "-q", "main"]);
    }

    /// `main` and the branch change the same file.
    pub(crate) fn conflicting_branch(&self, name: &str) {
        self.branch(name, "src/base.rs", "pub fn theirs() {}\n");
        self.commit("src/base.rs", "pub fn ours() {}\n", "feat: ours");
    }

    pub(crate) fn resolve(&self) {
        self.write(&self.root, "src/base.rs", "pub fn both() {}\n");
        self.git(&["add", "src/base.rs"]);
    }

    pub(crate) fn hook(&self, name: &str) -> PathBuf {
        self.root.join(".git").join("hooks").join(name)
    }

    pub(crate) fn append_to_hook(&self, name: &str, line: &str) {
        let mut content = fs::read_to_string(self.hook(name)).unwrap();
        content.push_str(line);
        content.push('\n');
        fs::write(self.hook(name), content).unwrap();
    }

    pub(crate) fn sidecar(&self) -> PathBuf {
        self.root
            .join(".ledgerful")
            .join("state")
            .join("pending_hook_tx")
    }

    pub(crate) fn storage(&self) -> StorageManager {
        let root = Utf8Path::from_path(&self.root).unwrap();
        StorageManager::open_read_only_sqlite_only(&Layout::new(root)).unwrap()
    }

    pub(crate) fn entries(&self) -> Vec<LedgerEntry> {
        let storage = self.storage();
        LedgerDb::new(storage.get_connection())
            .get_all_committed_ledger_entries()
            .unwrap()
    }

    pub(crate) fn count(&self) -> usize {
        self.entries().len()
    }

    pub(crate) fn entry(&self, summary_prefix: &str) -> LedgerEntry {
        self.entries()
            .into_iter()
            .find(|entry| entry.summary.starts_with(summary_prefix))
            .unwrap_or_else(|| panic!("no entry starts with {summary_prefix}"))
    }

    pub(crate) fn pending(&self) -> i64 {
        self.storage()
            .get_connection()
            .query_row(
                "SELECT COUNT(*) FROM transactions WHERE status = 'PENDING'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }

    pub(crate) fn assert_clean(&self) {
        assert_eq!(self.pending(), 0, "pending transaction left");
        assert!(!self.sidecar().exists(), "sidecar left");
        let status = self.ledgerful(&["ledger", "status", "--compact", "--exit-code"]);
        assert!(!status.contains("CRITICAL"), "{status}");
    }

    /// One more committed entry than `before`, and nothing left open.
    pub(crate) fn assert_one_more(&self, before: usize, what: &str) {
        assert_eq!(self.count(), before + 1, "{what}");
        self.assert_clean();
    }
}

#[test]
#[allow(non_snake_case)]
fn merge_commit_is_recorded_like_a_commit__slow() {
    for init_args in [&[][..], &["--enforce"][..]] {
        let repo = Repo::new(init_args);
        let before = repo.count();
        repo.git(&["merge", "--no-edit", "side"]);
        repo.assert_one_more(before, "merge");

        let entry = repo.entry("Merge branch");
        assert!(ledgerful::ledger::crypto::verify_ledger_entry_signature(
            &entry
        ));
        let additions: Option<i64> = repo
            .storage()
            .get_connection()
            .query_row(
                "SELECT cf.additions FROM changed_files cf
                 JOIN transactions t ON t.snapshot_id = cf.snapshot_id
                 WHERE t.tx_id = ?1 AND cf.path = 'src/side.rs'",
                [&entry.tx_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(additions, Some(1), "diff stats of the merge commit");

        repo.commit("src/next.rs", "pub fn next() {}\n", "feat: next");
        repo.assert_one_more(before + 1, "commit after the merge");
    }
}

#[test]
#[allow(non_snake_case)]
fn pull_with_merge_commit_is_recorded__slow() {
    let repo = Repo::new(&[]);
    let up = repo.tmp.path().join("up");
    let up_str = up.to_str().unwrap();
    repo.git(&["clone", "-q", ".", up_str]);
    repo.commit_in(&up, "src/up.rs", "pub fn up() {}\n", "feat: up");
    repo.commit("src/local.rs", "pub fn local() {}\n", "feat: local");

    let before = repo.count();
    repo.git(&["pull", "--no-rebase", "--no-edit", up_str, "main"]);
    repo.assert_one_more(before, "pull");
}

#[test]
#[allow(non_snake_case)]
fn fast_forward_squash_and_abort_leave_nothing__slow() {
    let repo = Repo::new(&[]);
    // Positive control: the hooks of this repository do run.
    let before = repo.count();
    repo.git(&["merge", "--no-edit", "side"]);
    repo.assert_one_more(before, "control merge");

    repo.branch("ahead", "src/ahead.rs", "pub fn ahead() {}\n");
    let before = repo.count();
    repo.git(&["merge", "--no-edit", "ahead"]);
    assert_eq!(repo.count(), before, "fast-forward");
    repo.assert_clean();

    let up = repo.tmp.path().join("up");
    let up_str = up.to_str().unwrap();
    repo.git(&["clone", "-q", ".", up_str]);
    repo.commit_in(&up, "src/up.rs", "pub fn up() {}\n", "feat: up");
    repo.git(&["pull", "--no-rebase", "--no-edit", up_str, "main"]);
    assert_eq!(repo.count(), before, "pull that fast-forwards");
    repo.assert_clean();

    repo.branch("squash", "src/squash.rs", "pub fn squash() {}\n");
    let before = repo.count();
    repo.git(&["merge", "--squash", "squash"]);
    assert_eq!(repo.count(), before, "squash");
    repo.assert_clean();
    repo.git(&["commit", "-q", "-m", "feat: squashed"]);
    repo.assert_one_more(before, "commit after squash");

    repo.conflicting_branch("clash");
    let before = repo.count();
    assert!(
        !repo
            .try_git(&["merge", "--no-edit", "clash"])
            .status
            .success()
    );
    repo.git(&["merge", "--abort"]);
    assert_eq!(repo.count(), before, "abort");
    repo.assert_clean();
}

#[test]
#[allow(non_snake_case)]
fn conflict_and_no_commit_merges_give_one_entry__slow() {
    let repo = Repo::new(&[]);
    repo.conflicting_branch("clash");
    let before = repo.count();
    assert!(
        !repo
            .try_git(&["merge", "--no-edit", "clash"])
            .status
            .success()
    );
    assert_eq!(repo.count(), before);
    repo.resolve();
    repo.git(&["commit", "-q", "--no-edit"]);
    repo.assert_one_more(before, "conflict then commit");

    let before = repo.count();
    repo.git(&["merge", "--no-commit", "--no-ff", "side"]);
    assert_eq!(repo.count(), before);
    repo.git(&["commit", "-q", "--no-edit"]);
    repo.assert_one_more(before, "no-commit then commit");
}

#[test]
#[allow(non_snake_case)]
fn merge_does_not_finish_an_open_transaction__slow() {
    for entity in ["notes/other.txt", "src/side.rs"] {
        let repo = Repo::new(&[]);
        repo.ledgerful(&[
            "ledger",
            "start",
            "--category",
            "FEATURE",
            "--message",
            "my other work",
            entity,
        ]);
        let before = repo.count();
        repo.git(&["merge", "--no-edit", "side"]);
        assert_eq!(repo.count(), before + 1, "{entity}");
        assert_eq!(repo.pending(), 1, "{entity}: the person's entry stays open");
        assert!(!repo.sidecar().exists(), "{entity}");
        assert!(
            repo.entries()
                .iter()
                .all(|entry| entry.summary != "my other work")
        );
        let merged = repo.entry("Merge branch");
        assert_eq!(
            merged.entity.ends_with("(merge)"),
            entity == "src/side.rs",
            "{}",
            merged.entity
        );
    }
}

/// `git commit` after a conflict is an ordinary commit and links the single
/// open transaction, as every ordinary commit does.
#[test]
#[allow(non_snake_case)]
fn hand_finished_merge_links_the_open_transaction_as_a_commit_does__slow() {
    let repo = Repo::new(&[]);
    repo.conflicting_branch("clash");
    assert!(
        !repo
            .try_git(&["merge", "--no-edit", "clash"])
            .status
            .success()
    );
    repo.ledgerful(&[
        "ledger",
        "start",
        "--category",
        "FEATURE",
        "--message",
        "resolve the clash",
        "src/base.rs",
    ]);
    let before = repo.count();
    repo.resolve();
    repo.git(&["commit", "-q", "--no-edit"]);
    repo.assert_one_more(before, "linked");
    repo.entry("resolve the clash");
}

#[test]
#[allow(non_snake_case)]
fn merge_no_verify_and_fast_forward_keep_a_foreign_sidecar__slow() {
    let repo = Repo::new(&[]);
    // Positive control: the hooks of this repository do run.
    let before = repo.count();
    repo.git(&["merge", "--no-edit", "side"]);
    repo.assert_one_more(before, "control merge");

    repo.branch("diverged", "src/diverged.rs", "pub fn diverged() {}\n");
    repo.commit("src/more.rs", "pub fn more() {}\n", "feat: more");
    repo.branch("ahead", "src/ahead.rs", "pub fn ahead() {}\n");

    // A sidecar for a commit that was never made, with the message of the
    // commit that the fast-forward brings.
    repo.write(&repo.root, "src/wip.rs", "pub fn wip() {}\n");
    repo.git(&["add", "src/wip.rs"]);
    let message = repo.root.join(".git").join("COMMIT_EDITMSG");
    fs::write(&message, "feat: ahead\n").unwrap();
    repo.ledgerful(&["internal", "hook-commit-msg", message.to_str().unwrap()]);
    repo.git(&["reset", "-q"]);
    fs::remove_file(repo.root.join("src/wip.rs")).unwrap();
    let planted = fs::read(repo.sidecar()).unwrap();
    let before = repo.count();

    repo.git(&["merge", "--no-edit", "ahead"]);
    assert_eq!(fs::read(repo.sidecar()).unwrap(), planted, "fast-forward");
    repo.git(&["merge", "--no-verify", "--no-edit", "diverged"]);
    assert_eq!(fs::read(repo.sidecar()).unwrap(), planted, "--no-verify");
    assert_eq!(repo.count(), before);
    assert_eq!(repo.pending(), 1);
}

#[test]
#[allow(non_snake_case)]
fn post_merge_failure_does_not_fail_git__slow() {
    let repo = Repo::new(&[]);
    repo.append_to_hook(
        "commit-msg",
        "echo broken > .ledgerful/state/pending_hook_tx",
    );
    let output = repo.git(&["merge", "--no-edit", "side"]);
    assert!(output.contains("CRITICAL"), "{output}");
    repo.git(&["rev-parse", "--verify", "HEAD^2"]);
}

#[test]
#[allow(non_snake_case)]
fn merge_message_changed_by_a_later_hook_is_recorded__slow() {
    let repo = Repo::new(&[]);
    repo.append_to_hook(
        "commit-msg",
        "printf '\\nReviewed-by: someone\\n' >> \"$1\"",
    );
    let before = repo.count();
    repo.git(&["merge", "--no-edit", "side"]);
    let message = repo.git(&["log", "-1", "--format=%B"]);
    assert!(message.contains("Reviewed-by"), "{message}");
    repo.assert_one_more(before, "changed message");
}

#[test]
#[allow(non_snake_case)]
fn doctor_refresh_adds_post_merge_and_keeps_user_hook__slow() {
    let repo = Repo::new(&[]);
    let hook = repo.hook("post-merge");
    fs::remove_file(&hook).unwrap();
    let report = repo.doctor(&["--json"]);
    assert!(report.contains(MISSING), "{report}");
    let preview = repo.doctor(&["--apply-hook-refresh", "--dry-run", "--json"]);
    assert!(preview.contains(MISSING), "{preview}");
    assert!(!hook.exists(), "dry run wrote the hook");

    repo.doctor(&["--apply-hook-refresh"]);
    let added = fs::read_to_string(&hook).unwrap();
    assert!(
        added.starts_with("#!/bin/sh\n") && added.contains(MARKER),
        "{added}"
    );
    let before = repo.count();
    repo.git(&["merge", "--no-edit", "side"]);
    repo.assert_one_more(before, "after refresh");

    // The mode of the file stays executable: only its content is replaced.
    fs::write(&hook, "#!/bin/sh\necho user-hook\nexit 0\n").unwrap();
    repo.doctor(&["--apply-hook-refresh"]);
    repo.branch("again", "src/again.rs", "pub fn again() {}\n");
    repo.commit("src/more.rs", "pub fn more() {}\n", "feat: more");
    let before = repo.count();
    let output = repo.git(&["merge", "--no-edit", "again"]);
    assert!(output.contains("user-hook"), "{output}");
    repo.assert_one_more(before, "beside the user's hook");

    for other in [
        &b"#!/usr/bin/env python3\nprint('user')\n"[..],
        &b"#!/bin/sh\n# caf\xe9\n"[..],
    ] {
        fs::write(&hook, other).unwrap();
        let refreshed = repo.doctor(&["--apply-hook-refresh"]);
        assert!(refreshed.contains("post-merge"), "{refreshed}");
        let repaired = repo.ledgerful(&["update", "--repair-hooks"]);
        assert!(repaired.contains("post-merge"), "{repaired}");
        assert_eq!(fs::read(&hook).unwrap(), other);
    }
}

#[test]
#[allow(non_snake_case)]
fn octopus_and_linked_worktree_merges_are_recorded__slow() {
    let repo = Repo::new(&[]);
    repo.branch("second", "src/second.rs", "pub fn second() {}\n");
    repo.commit("src/more.rs", "pub fn more() {}\n", "feat: more");
    let before = repo.count();
    repo.git(&["merge", "--no-edit", "side", "second"]);
    repo.git(&["rev-parse", "--verify", "HEAD^3"]);
    repo.assert_one_more(before, "octopus");

    repo.branch("third", "src/third.rs", "pub fn third() {}\n");
    let worktree = repo.tmp.path().join("wt");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "linked",
        worktree.to_str().unwrap(),
    ]);
    repo.commit_in(
        &worktree,
        "src/linked.rs",
        "pub fn linked() {}\n",
        "feat: linked",
    );
    let before = repo.count();
    repo.git_in(&worktree, &["merge", "--no-edit", "third"]);
    repo.assert_one_more(before, "linked worktree");
}
