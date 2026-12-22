use crate::git::status::normalize_filter_path;
use crate::git::{ChangeType, FileChange};
use miette::Result;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Parse `git diff --name-status` output into `FileChange` values.
fn parse_name_status_output(stdout: &str) -> Vec<FileChange> {
    let mut changes = Vec::new();
    for line in stdout.lines().filter(|l| !l.is_empty()) {
        let mut parts = line.splitn(3, '\t');
        let status = parts.next().unwrap_or("").trim();
        let path_a = parts.next().unwrap_or("").trim();
        let path_b = parts.next().map(str::trim);

        let (change_type, path) = if status.starts_with('R') {
            // Renamed: status is R<score>, path_a=old, path_b=new
            let new_path = path_b.unwrap_or(path_a);
            (
                ChangeType::Renamed {
                    old_path: PathBuf::from(path_a),
                },
                PathBuf::from(new_path),
            )
        } else {
            let ct = match status {
                "A" => ChangeType::Added,
                "D" => ChangeType::Deleted,
                _ => ChangeType::Modified,
            };
            (ct, PathBuf::from(path_a))
        };

        changes.push(FileChange {
            path,
            change_type,
            is_staged: true,
        });
    }
    changes
}

/// Detect whether a git-diff failure is because the base commit is missing from
/// the local clone (typical shallow checkout with `fetch-depth: 1`).
pub(super) fn is_missing_base_commit_error(stderr: &str) -> bool {
    let lowered = stderr.to_lowercase();
    lowered.contains("not a valid object name")
        || lowered.contains("unknown revision")
        || lowered.contains("bad revision")
        || lowered.contains("does not exist")
        || lowered.contains("invalid symmetric difference expression")
}

/// Format the actionable fetch-depth error.
fn missing_base_commit_error(base_ref: &str) -> miette::Error {
    miette::miette!(
        "base commit '{}' is not present in the local clone.\n       This usually means the checkout was shallow (fetch-depth: 1).\n       Fix: set `fetch-depth: 0` in your actions/checkout step, or fetch the base ref explicitly.",
        base_ref
    )
}

/// Collect changed files by running `git diff --name-status <base_ref>...HEAD`.
/// Returns a `Vec<FileChange>` with accurate `ChangeType` values per entry.
///
/// `pub(crate)` so `change-context` can build a base-ref `RepoSnapshot` and run
/// the in-memory impact path without calling silent-persist helpers.
///
/// Resolves `base_ref` to a commit OID first so option-like values
/// (e.g. `--output=…`) cannot be interpreted as `git diff` options.
pub(crate) fn files_changed_since(
    repo_root: &std::path::Path,
    base_ref: &str,
) -> Result<Vec<FileChange>> {
    let resolved = resolve_commit_oid(repo_root, base_ref)?;
    files_changed_between(repo_root, &format!("{resolved}...HEAD"), base_ref)
}

/// Resolve a user-supplied revision to a full commit OID.
///
/// Rejects empty / option-like values, then uses
/// `git rev-parse --verify --end-of-options <rev>^{commit}`.
pub(crate) fn resolve_commit_oid(repo_root: &std::path::Path, rev: &str) -> Result<String> {
    let rev = rev.trim();
    if rev.is_empty() {
        return Err(miette::miette!("git revision must not be empty"));
    }
    if rev.starts_with('-') {
        return Err(miette::miette!(
            "git revision must not start with '-': refused option-like ref '{rev}'"
        ));
    }
    let peel = format!("{rev}^{{commit}}");
    let output = crate::git::git_command()?
        .args(["rev-parse", "--verify", "--end-of-options", &peel])
        .current_dir(repo_root)
        .output()
        .map_err(|e| miette::miette!("Failed to run git rev-parse: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if is_missing_base_commit_error(&stderr) {
            return Err(missing_base_commit_error(rev));
        }
        return Err(miette::miette!(
            "git rev-parse --verify failed for '{rev}': {}",
            stderr.trim()
        ));
    }
    let oid = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if oid.is_empty() || oid.starts_with('-') {
        return Err(miette::miette!(
            "git rev-parse returned an unusable OID for '{rev}'"
        ));
    }
    Ok(oid)
}

/// Collect changed files by running `git diff --name-status <range>`.
/// `base_ref_for_errors` is used when formatting the missing-base-commit hint.
///
/// Prefer resolved commit OIDs in `range` (see [`resolve_commit_oid`]) so
/// untrusted ref strings cannot inject git options.
pub(crate) fn files_changed_between(
    repo_root: &std::path::Path,
    range: &str,
    base_ref_for_errors: &str,
) -> Result<Vec<FileChange>> {
    // Guard residual option injection if a caller passes a raw range.
    if range.trim_start().starts_with('-') {
        return Err(miette::miette!(
            "git diff range must not start with '-': refused '{range}'"
        ));
    }
    let output = crate::git::git_command()?
        .args(["diff", "--name-status", "--end-of-options", range])
        .current_dir(repo_root)
        .output()
        .map_err(|e| miette::miette!("Failed to run git diff: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if is_missing_base_commit_error(&stderr) {
            return Err(missing_base_commit_error(base_ref_for_errors));
        }
        return Err(miette::miette!(
            "git diff --name-status {} failed: {}",
            range,
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_name_status_output(&stdout))
}

fn git_output(repo_root: &Path, args: &[&str]) -> Result<std::process::Output> {
    crate::git::git_command()?
        .args(args)
        .current_dir(repo_root)
        .output()
        .map_err(|e| miette::miette!("Failed to run git {}: {e}", args.join(" ")))
}

fn git_failure(args: &[&str], output: &std::process::Output) -> miette::Error {
    miette::miette!(
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

/// The merge base of `base_ref` and `HEAD`. A shallow clone, an unknown ref, no
/// common commit or several merge bases are errors.
pub(crate) fn merge_base_commit(repo_root: &Path, base_ref: &str) -> Result<String> {
    let args = ["rev-parse", "--is-shallow-repository"];
    let output = git_output(repo_root, &args)?;
    if !output.status.success() {
        return Err(git_failure(&args, &output));
    }
    if String::from_utf8_lossy(&output.stdout).trim() != "false" {
        return Err(miette::miette!(
            "this clone is shallow, so the merge base cannot be trusted; run `git fetch --unshallow` or set `fetch-depth: 0`"
        ));
    }
    let base = resolve_commit_oid(repo_root, base_ref)?;
    let args = ["merge-base", "--all", base.as_str(), "HEAD"];
    let output = git_output(repo_root, &args)?;
    let no_common = || miette::miette!("'{base_ref}' and HEAD have no merge base");
    if !output.status.success() {
        if output.status.code() == Some(1) && output.stderr.is_empty() {
            return Err(no_common());
        }
        return Err(git_failure(&args, &output));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut bases = stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let merge_base = bases.next().ok_or_else(no_common)?;
    if bases.next().is_some() {
        return Err(miette::miette!(
            "'{base_ref}' and HEAD have more than one merge base; merge the base into this branch first"
        ));
    }
    Ok(merge_base.to_string())
}

/// Everything that differs between `commit` and the files on disk: the diff of
/// the commit against the work tree, then the live status for paths that the
/// diff does not hold (untracked files, and files put back to the old text).
/// Ignore patterns are not applied.
pub(crate) fn files_changed_against_work_tree(
    repo_root: &Path,
    commit: &str,
) -> Result<Vec<FileChange>> {
    let args = [
        "diff",
        "--name-status",
        "-z",
        "-M",
        "--no-relative",
        "--ignore-submodules=none",
        commit,
        "--",
    ];
    let output = git_output(repo_root, &args)?;
    if !output.status.success() {
        return Err(git_failure(&args, &output));
    }
    let mut changes = parse_name_status_z(&output.stdout)?;

    let repo = crate::git::repo::open_repo(repo_root)?;
    let live = crate::git::status::get_repo_status(&repo)?;
    let held: HashSet<String> = changes
        .iter()
        .map(|change| normalize_filter_path(&change.path))
        .collect();
    let renamed_away: HashSet<String> = changes
        .iter()
        .filter_map(old_path)
        .map(normalize_filter_path)
        .collect();
    // The old path of a rename is not held: a new file can stand there.
    changes.extend(live.into_iter().filter(|change| {
        !held.contains(&normalize_filter_path(&change.path))
            || old_path(change)
                .map(normalize_filter_path)
                .is_some_and(|old| !held.contains(&old) && !renamed_away.contains(&old))
    }));

    // `git rm --cached` shows as deleted although the file is still on disk.
    for change in &mut changes {
        if change.change_type == ChangeType::Deleted
            && repo_root
                .join(&change.path)
                .symlink_metadata()
                .is_ok_and(|meta| !meta.is_dir())
        {
            change.change_type = ChangeType::Modified;
        }
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(changes)
}

fn old_path(change: &FileChange) -> Option<&Path> {
    match &change.change_type {
        ChangeType::Renamed { old_path } => Some(old_path.as_path()),
        _ => None,
    }
}

/// Parse `git diff --name-status -z`. Anything unexpected is an error.
fn parse_name_status_z(stdout: &[u8]) -> Result<Vec<FileChange>> {
    let text = std::str::from_utf8(stdout)
        .map_err(|_| miette::miette!("git diff listed a path that is not valid UTF-8"))?;
    let mut changes = Vec::new();
    if text.is_empty() {
        return Ok(changes);
    }
    let truncated = || miette::miette!("git diff returned a truncated file list");
    let mut fields = text.strip_suffix('\0').ok_or_else(truncated)?.split('\0');
    while let Some(status) = fields.next() {
        let mut next_path = || {
            fields
                .next()
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .ok_or_else(truncated)
        };
        let (change_type, path) = match status.chars().next() {
            Some('A') => (ChangeType::Added, next_path()?),
            Some('D') => (ChangeType::Deleted, next_path()?),
            Some('M' | 'T' | 'U') => (ChangeType::Modified, next_path()?),
            Some('R') => {
                let old_path = next_path()?;
                (ChangeType::Renamed { old_path }, next_path()?)
            }
            Some('C') => {
                next_path()?;
                (ChangeType::Added, next_path()?)
            }
            _ => {
                return Err(miette::miette!(
                    "git diff returned an unknown status '{status}'"
                ));
            }
        };
        changes.push(FileChange {
            path,
            change_type,
            is_staged: true,
        });
    }
    Ok(changes)
}

/// Parse a `--pr <RANGE>` value into `(base_ref, head_ref, git_range)`.
///
/// Supports `base...head`, `base..head`, or a bare `base` (default head to
/// `HEAD`). Validates that base is non-empty. `git_range` is the normalized
/// three-dot range to pass to `git diff --name-status`.
///
/// Two-dot (`A..B`) is normalized to three-dot (`A...B`) because, in git,
/// `A..B` diffs A against B directly while `A...B` diffs merge-base(A,B)
/// against B. For PR risk assessment three-dot is always correct: two-dot
/// can include base-branch changes that are not part of the PR.
pub(crate) fn parse_pr_range(range: &str) -> Result<(String, String, String)> {
    let trimmed = range.trim();
    if trimmed.is_empty() {
        return Err(miette::miette!("--pr range must not be empty"));
    }

    let (base, head, normalized_git_range) = if let Some(pos) = trimmed.find("...") {
        let (base, head) = trimmed.split_at(pos);
        (base, &head[3..], trimmed.to_string())
    } else if let Some(pos) = trimmed.find("..") {
        let (base, head) = trimmed.split_at(pos);
        let head = &head[2..];
        let normalized = format!("{}...{}", base, head);
        (base, head, normalized)
    } else {
        (trimmed, "HEAD", format!("{}...HEAD", trimmed))
    };

    let base = base.trim();
    let head = head.trim();

    if base.is_empty() {
        return Err(miette::miette!(
            "--pr range '{}' has an empty base ref",
            range
        ));
    }
    if head.is_empty() {
        return Err(miette::miette!(
            "--pr range '{}' has an empty head ref",
            range
        ));
    }

    Ok((base.to_string(), head.to_string(), normalized_git_range))
}

#[cfg(test)]
mod work_tree_tests {
    use super::*;
    use std::fs;
    use std::process::Command;
    use tempfile::tempdir;

    fn git(cwd: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git command");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn write(dir: &Path, path: &str, body: &str) {
        let full = dir.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("dirs");
        fs::write(full, body).expect("write");
    }

    fn commit_all(dir: &Path, message: &str) {
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-m", message]);
    }

    /// `base` is the first commit; work happens on `work`.
    fn repo(dir: &Path) {
        git(dir, &["init"]);
        git(dir, &["config", "core.autocrlf", "false"]);
        write(dir, "kept.txt", "kept\n");
        write(dir, "gone.txt", "gone\n");
        write(dir, "old_name.txt", "one\ntwo\nthree\nfour\n");
        write(dir, "reverted.txt", "first\n");
        commit_all(dir, "init");
        git(dir, &["branch", "base"]);
        git(dir, &["checkout", "-b", "work"]);
    }

    fn compare(dir: &Path) -> Vec<(String, ChangeType)> {
        let merge_base = merge_base_commit(dir, "base").expect("merge base");
        files_changed_against_work_tree(dir, &merge_base)
            .expect("changes")
            .into_iter()
            .map(|change| (normalize_filter_path(&change.path), change.change_type))
            .collect()
    }

    fn paths(changes: &[(String, ChangeType)]) -> Vec<&str> {
        changes.iter().map(|(path, _)| path.as_str()).collect()
    }

    #[test]
    fn base_compare_lists_committed_uncommitted_and_untracked() {
        let tmp = tempdir().expect("tempdir");
        let dir = tmp.path();
        repo(dir);
        write(dir, "committed.txt", "c\n");
        write(dir, "gr\u{fc}n.txt", "non-ascii\n");
        write(dir, "reverted.txt", "second\n");
        fs::remove_file(dir.join("gone.txt")).expect("delete");
        git(dir, &["mv", "old_name.txt", "new_name.txt"]);
        commit_all(dir, "work");
        write(dir, "reverted.txt", "first\n");
        write(dir, "kept.txt", "dirty\n");
        write(dir, "untracked_test.txt", "u\n");

        let changes = compare(dir);
        for expected in [
            "committed.txt",
            "gr\u{fc}n.txt",
            "reverted.txt",
            "gone.txt",
            "new_name.txt",
            "kept.txt",
            "untracked_test.txt",
        ] {
            assert!(
                paths(&changes).contains(&expected),
                "{expected}: {changes:?}"
            );
        }
        assert!(changes.contains(&("gone.txt".to_string(), ChangeType::Deleted)));
        assert!(changes.contains(&(
            "new_name.txt".to_string(),
            ChangeType::Renamed {
                old_path: PathBuf::from("old_name.txt")
            }
        )));
    }

    #[test]
    fn base_compare_keeps_a_new_file_at_the_old_path_of_a_rename() {
        let tmp = tempdir().expect("tempdir");
        let dir = tmp.path();
        repo(dir);
        git(dir, &["mv", "old_name.txt", "new_name.txt"]);
        let renamed = (
            "new_name.txt".to_string(),
            ChangeType::Renamed {
                old_path: PathBuf::from("old_name.txt"),
            },
        );
        assert_eq!(compare(dir), std::slice::from_ref(&renamed), "staged");

        commit_all(dir, "rename");
        write(dir, "old_name.txt", "something else\n");
        assert_eq!(
            compare(dir),
            [renamed, ("old_name.txt".to_string(), ChangeType::Added)]
        );
    }

    #[test]
    fn base_compare_leaves_out_changes_made_on_the_base() {
        let tmp = tempdir().expect("tempdir");
        let dir = tmp.path();
        repo(dir);
        write(dir, "mine.txt", "m\n");
        commit_all(dir, "work");
        git(dir, &["checkout", "base"]);
        write(dir, "theirs.txt", "t\n");
        commit_all(dir, "base moved");
        git(dir, &["checkout", "work"]);

        assert_eq!(paths(&compare(dir)), ["mine.txt"]);
    }

    #[test]
    fn base_compare_is_empty_when_nothing_changed() {
        let tmp = tempdir().expect("tempdir");
        repo(tmp.path());
        assert!(compare(tmp.path()).is_empty());
    }

    #[test]
    fn base_compare_keeps_a_file_removed_from_the_index_as_present() {
        let tmp = tempdir().expect("tempdir");
        let dir = tmp.path();
        repo(dir);
        git(dir, &["rm", "--cached", "kept.txt"]);
        let changes = compare(dir);
        assert!(
            changes
                .iter()
                .all(|(_, change)| *change != ChangeType::Deleted),
            "{changes:?}"
        );
        assert!(paths(&changes).contains(&"kept.txt"), "{changes:?}");
    }

    #[test]
    fn base_compare_refuses_unknown_option_like_and_unrelated_refs() {
        let tmp = tempdir().expect("tempdir");
        let dir = tmp.path();
        repo(dir);
        assert!(merge_base_commit(dir, "no-such-ref").is_err());
        let option = merge_base_commit(dir, "--output=x").expect_err("option-like");
        assert!(format!("{option}").contains("option-like"), "{option}");

        let tree = git(dir, &["rev-parse", "HEAD^{tree}"]);
        let lone = git(dir, &["commit-tree", &tree, "-m", "unrelated"]);
        let err = merge_base_commit(dir, &lone).expect_err("unrelated histories");
        assert!(format!("{err}").contains("no merge base"), "{err}");
    }

    #[test]
    fn base_compare_refuses_a_shallow_clone() {
        let tmp = tempdir().expect("tempdir");
        let dir = tmp.path();
        repo(dir);
        let head = git(dir, &["rev-parse", "HEAD"]);
        fs::write(dir.join(".git").join("shallow"), format!("{head}\n")).expect("shallow");
        let err = merge_base_commit(dir, "base").expect_err("shallow");
        assert!(format!("{err}").contains("shallow"), "{err}");
    }

    #[test]
    fn name_status_z_rejects_truncated_and_unknown_records() {
        assert!(parse_name_status_z(b"M\0a.txt").is_err());
        assert!(parse_name_status_z(b"R100\0a.txt\0").is_err());
        assert!(parse_name_status_z(b"Z\0a.txt\0").is_err());
        assert!(parse_name_status_z(b"").expect("empty").is_empty());
    }
}
