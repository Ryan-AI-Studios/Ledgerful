use super::{
    ChangedFileCompleteness, ChangedFileInput, ChangedFileKind, ChangedFileLimits,
    ChangedFilesError, Observation, TreePaths,
};
use crate::change_evidence::{
    buffer::MemoryBudget,
    git::{TreeDecodePolicy, exact_oid},
};
use crate::state::storage::change_evidence::writes::prepared::{GitPartialReason, PreparedGit};
use std::{
    cmp::Ordering,
    collections::BTreeMap,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

fn git_command(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("missing-fixture-config"))
        .env("XDG_CONFIG_HOME", root.join("missing-fixture-xdg-config"))
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_AUTHOR_NAME", "Fixture Operator")
        .env("GIT_COMMITTER_NAME", "Fixture Operator")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .args(args);
    command
}

fn git_bytes(root: &Path, args: &[&str]) -> Vec<u8> {
    let result = git_command(root, args).output().unwrap();
    assert!(result.status.success(), "{:?}: {:?}", args, result.stderr);
    result.stdout
}

fn git_with_input(root: &Path, args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut child = git_command(root, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input).unwrap();
    }
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

fn git_status_success(root: &Path, args: &[&str]) -> bool {
    git_command(root, args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn git_object_exists(root: &Path, oid: &str) -> bool {
    git_status_success(root, &["cat-file", "-e", oid])
}

fn git(root: &Path, args: &[&str]) -> String {
    String::from_utf8(git_bytes(root, args))
        .unwrap()
        .trim()
        .to_owned()
}

fn physical_root(dir: &tempfile::TempDir) -> PathBuf {
    #[cfg(windows)]
    let physical = dunce::canonicalize(dir.path()).expect("canonicalize private fixture");
    #[cfg(not(windows))]
    let physical = dir.path().to_path_buf();
    physical
}

fn init_repo(root: &Path) {
    git(
        root,
        &["init", "--quiet", "--object-format=sha1", "--template="],
    );
    git(root, &["config", "core.autocrlf", "false"]);
}

fn write_bytes(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn head_hex(root: &Path) -> String {
    git(root, &["rev-parse", "HEAD"])
}

fn loose_object_path(root: &Path, hex: &str) -> PathBuf {
    let (fanout, leaf) = hex.split_at(2);
    root.join(".git").join("objects").join(fanout).join(leaf)
}

struct OptionalStatsHook;

impl OptionalStatsHook {
    fn pinned() -> Self {
        super::optional_stats_test_hook::reset();
        super::optional_stats_test_hook::set_clock(Some(Instant::now()), Duration::ZERO);
        super::optional_stats_test_hook::set_slice(Some(Duration::from_secs(3600)));
        Self
    }

    fn failing() -> Self {
        let guard = Self::pinned();
        super::optional_stats_test_hook::set_fail(true);
        guard
    }
}

impl Drop for OptionalStatsHook {
    fn drop(&mut self) {
        super::optional_stats_test_hook::reset();
    }
}

type Counts = (Option<u64>, Option<u64>, Option<bool>);
type ObservedRows = BTreeMap<String, (ChangedFileKind, Counts)>;
type ObservedWork = (ObservedRows, Option<usize>);

#[derive(Clone, Copy)]
struct ObserveOptions {
    read_bytes: usize,
    memory_bytes: usize,
    work_units: usize,
    limits: ChangedFileLimits,
    measured: bool,
}

impl ObserveOptions {
    fn new(
        read_bytes: usize,
        memory_bytes: usize,
        work_units: usize,
        limits: ChangedFileLimits,
        measured: bool,
    ) -> Self {
        Self {
            read_bytes,
            memory_bytes,
            work_units,
            limits,
            measured,
        }
    }
}

fn observed(
    root: &Path,
    base: &str,
    head: &str,
    bytes: usize,
    work_units: usize,
) -> Result<ObservedRows, ChangedFilesError> {
    observed_with(
        root,
        base,
        head,
        bytes,
        bytes,
        work_units,
        ChangedFileLimits {
            rows: 100,
            path_bytes: 100 * 1024,
        },
    )
}

fn observed_with(
    root: &Path,
    base: &str,
    head: &str,
    read_bytes: usize,
    memory_bytes: usize,
    work_units: usize,
    limits: ChangedFileLimits,
) -> Result<ObservedRows, ChangedFilesError> {
    let interrupted = AtomicBool::new(false);
    let memory = MemoryBudget::new(memory_bytes);
    let mut observation = Observation::open(
        root,
        Instant::now() + Duration::from_secs(60),
        &interrupted,
        read_bytes,
        work_units,
        &memory,
    )
    .unwrap();
    let changed = observation.observe_changed_files(
        exact_oid(head.as_bytes()).unwrap(),
        exact_oid(base.as_bytes()).unwrap(),
        limits,
    )?;
    let files: ObservedRows = changed
        .files()
        .iter()
        .map(|file| {
            (
                file.path().to_owned(),
                (file.kind, (file.additions, file.deletions, file.is_binary)),
            )
        })
        .collect();
    Ok(files)
}

fn observed_with_work(
    root: &Path,
    base: &str,
    head: &str,
    options: ObserveOptions,
) -> Result<ObservedWork, ChangedFilesError> {
    let interrupted = AtomicBool::new(false);
    let memory = MemoryBudget::new(options.memory_bytes);
    let mut observation = Observation::open(
        root,
        Instant::now() + Duration::from_secs(60),
        &interrupted,
        options.read_bytes,
        options.work_units,
        &memory,
    )
    .unwrap();
    let head = exact_oid(head.as_bytes()).unwrap();
    let base = exact_oid(base.as_bytes()).unwrap();
    let changed = if options.measured {
        observation.observe_changed_files(head, base, options.limits)?
    } else {
        observation.observe_changed_files_unmeasured(head, base, options.limits)?
    };
    let remaining = observation.work.remaining_units();
    let files: ObservedRows = changed
        .files()
        .iter()
        .map(|file| {
            (
                file.path().to_owned(),
                (file.kind, (file.additions, file.deletions, file.is_binary)),
            )
        })
        .collect();
    Ok((files, remaining))
}

fn numstat_oracle(
    root: &Path,
    base: &str,
    head: &str,
    rename_flag: &str,
) -> BTreeMap<String, Counts> {
    let raw = git_bytes(root, &["diff", "--numstat", "-z", rename_flag, base, head]);
    let text = String::from_utf8_lossy(&raw);
    let mut tokens = text.split('\0').filter(|token| !token.is_empty());
    let mut rows: BTreeMap<String, Counts> = BTreeMap::new();
    while let Some(token) = tokens.next() {
        let mut fields = token.splitn(3, '\t');
        let adds = fields.next().unwrap();
        let dels = fields.next().unwrap();
        let tail = fields.next().unwrap_or("");
        let path = if tail.is_empty() {
            let _old_path = tokens.next().unwrap();
            tokens.next().unwrap().to_owned()
        } else {
            tail.to_owned()
        };
        let counts = if adds == "-" && dels == "-" {
            (None, None, Some(true))
        } else {
            (
                Some(adds.parse().unwrap()),
                Some(dels.parse().unwrap()),
                Some(false),
            )
        };
        rows.insert(path, counts);
    }
    rows
}

fn counts_only(map: ObservedRows) -> BTreeMap<String, Counts> {
    map.into_iter()
        .map(|(path, (_, counts))| (path, counts))
        .collect()
}

fn shapes_only(map: &ObservedRows) -> BTreeMap<String, ChangedFileKind> {
    map.iter()
        .map(|(path, (kind, _))| (path.clone(), *kind))
        .collect()
}

struct ObservedBudgets {
    rows: ObservedRows,
    work_remaining: Option<usize>,
    read_remaining: usize,
    memory_remaining: usize,
}

fn observed_with_budgets(
    root: &Path,
    base: &str,
    head: &str,
    options: ObserveOptions,
) -> Result<ObservedBudgets, ChangedFilesError> {
    let interrupted = AtomicBool::new(false);
    let memory = MemoryBudget::new(options.memory_bytes);
    let mut observation = Observation::open(
        root,
        Instant::now() + Duration::from_secs(60),
        &interrupted,
        options.read_bytes,
        options.work_units,
        &memory,
    )
    .unwrap();
    let head = exact_oid(head.as_bytes()).unwrap();
    let base = exact_oid(base.as_bytes()).unwrap();
    let changed = if options.measured {
        observation.observe_changed_files(head, base, options.limits)?
    } else {
        observation.observe_changed_files_unmeasured(head, base, options.limits)?
    };
    let rows: ObservedRows = changed
        .files()
        .iter()
        .map(|file| {
            (
                file.path().to_owned(),
                (file.kind, (file.additions, file.deletions, file.is_binary)),
            )
        })
        .collect();
    Ok(ObservedBudgets {
        rows,
        work_remaining: observation.work.remaining_units(),
        read_remaining: observation.io.remaining_units(),
        memory_remaining: memory.remaining(),
    })
}

fn measurable_pair_repo() -> (tempfile::TempDir, PathBuf, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);
    write_bytes(&root, "keep.txt", b"one\ntwo\nthree\n");
    write_bytes(&root, "drop.txt", b"gone\n");
    write_bytes(&root, "bin.dat", b"\0old\n");
    git(&root, &["add", "--", "keep.txt", "drop.txt", "bin.dat"]);
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    write_bytes(&root, "keep.txt", b"one\nTWO\nthree\nfour\n");
    write_bytes(&root, "bin.dat", b"plain\n");
    fs::remove_file(root.join("drop.txt")).unwrap();
    write_bytes(&root, "added.txt", b"new1\nnew2\n");
    git(
        &root,
        &["add", "--", "keep.txt", "drop.txt", "bin.dat", "added.txt"],
    );
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);
    (dir, root, base, head)
}

fn rows_from(changed: &super::ChangedFiles<'_>) -> ObservedRows {
    changed
        .files()
        .iter()
        .map(|file| {
            (
                file.path().to_owned(),
                (file.kind, (file.additions, file.deletions, file.is_binary)),
            )
        })
        .collect()
}

#[test]
fn changed_files_omit_only_changes_with_unrepresentable_paths() {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(windows)]
    let physical = dunce::canonicalize(dir.path()).expect("canonicalize private fixture");
    #[cfg(windows)]
    let root = physical.as_path();
    #[cfg(not(windows))]
    let root = dir.path();
    git(
        root,
        &["init", "--quiet", "--object-format=sha1", "--template="],
    );
    fs::create_dir(root.join("docs folder")).unwrap();
    fs::write(root.join("docs folder/guide.md"), "first guide\n").unwrap();
    fs::write(root.join("café.txt"), "unique note\n").unwrap();
    fs::write(root.join("readme.md"), "first readme\n").unwrap();
    git(root, &["add", "--all"]);
    git(root, &["commit", "--quiet", "-m", "first"]);
    let parent = exact_oid(git(root, &["rev-parse", "HEAD"]).as_bytes()).unwrap();

    fs::write(root.join("readme.md"), "second readme\n").unwrap();
    git(root, &["commit", "--quiet", "-am", "second"]);
    let middle = exact_oid(git(root, &["rev-parse", "HEAD"]).as_bytes()).unwrap();

    fs::write(root.join("docs folder/guide.md"), "second guide\n").unwrap();
    fs::write(root.join("readme.md"), "third readme\n").unwrap();
    fs::rename(root.join("café.txt"), root.join("note.txt")).unwrap();
    git(root, &["add", "--all"]);
    git(root, &["commit", "--quiet", "-m", "third"]);
    let head = exact_oid(git(root, &["rev-parse", "HEAD"]).as_bytes()).unwrap();

    let interrupted = AtomicBool::new(false);
    let memory = MemoryBudget::new(4 * 1024 * 1024);
    let mut observation = Observation::open(
        root,
        Instant::now() + Duration::from_secs(10),
        &interrupted,
        4 * 1024 * 1024,
        10 * 1024 * 1024,
        &memory,
    )
    .unwrap();
    let limits = ChangedFileLimits {
        rows: 1,
        path_bytes: 100,
    };

    let complete = observation
        .observe_changed_files(middle, parent, limits)
        .unwrap();
    assert_eq!(complete.completeness, ChangedFileCompleteness::Complete);
    assert_eq!(complete.files()[0].path(), "readme.md");

    let partial = observation
        .observe_changed_files(head, middle, limits)
        .unwrap();
    assert_eq!(
        partial.completeness,
        ChangedFileCompleteness::Partial {
            projection_limited: false,
            paths_omitted: true,
            entries_omitted: false,
            rewrites_unresolved: false,
        }
    );
    assert_eq!(partial.total, Some(3));
    assert_eq!(partial.omitted, Some(2));
    assert_eq!(partial.files().len(), 1);
    assert_eq!(partial.files()[0].kind, ChangedFileKind::Modified);
    assert_eq!(partial.files()[0].path(), "readme.md");

    let pair = observation.observe_commit_pair(head, middle).unwrap();
    assert_eq!(
        observation
            .walk_verified_tree(
                pair.head_tree,
                TreePaths::Strict,
                TreeDecodePolicy::OrdinaryAndSpecial,
            )
            .err(),
        Some("unsupported-tree-path")
    );
}

#[cfg(target_os = "linux")]
#[test]
fn changed_files_omit_case_aliases_and_descendants() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(
        root,
        &["init", "--quiet", "--object-format=sha1", "--template="],
    );
    git(root, &["config", "core.ignorecase", "false"]);
    fs::create_dir(root.join("Docs")).unwrap();
    fs::create_dir(root.join("docs")).unwrap();
    fs::write(root.join("Docs/guide.md"), "first guide\n").unwrap();
    fs::write(root.join("docs/notes.md"), "first notes\n").unwrap();
    fs::write(root.join("readme.md"), "first readme\n").unwrap();
    git(root, &["add", "--all"]);
    git(root, &["commit", "--quiet", "-m", "first"]);
    let parent = exact_oid(git(root, &["rev-parse", "HEAD"]).as_bytes()).unwrap();

    fs::write(root.join("readme.md"), "second readme\n").unwrap();
    git(root, &["commit", "--quiet", "-am", "second"]);
    let middle = exact_oid(git(root, &["rev-parse", "HEAD"]).as_bytes()).unwrap();

    fs::write(root.join("Docs/guide.md"), "second guide\n").unwrap();
    fs::write(root.join("docs/notes.md"), "second notes\n").unwrap();
    fs::write(root.join("readme.md"), "third readme\n").unwrap();
    git(root, &["commit", "--quiet", "-am", "third"]);
    let head = exact_oid(git(root, &["rev-parse", "HEAD"]).as_bytes()).unwrap();

    let interrupted = AtomicBool::new(false);
    let memory = MemoryBudget::new(4 * 1024 * 1024);
    let mut observation = Observation::open(
        root,
        Instant::now() + Duration::from_secs(10),
        &interrupted,
        4 * 1024 * 1024,
        10 * 1024 * 1024,
        &memory,
    )
    .unwrap();
    let limits = ChangedFileLimits {
        rows: 10,
        path_bytes: 100,
    };

    let complete = observation
        .observe_changed_files(middle, parent, limits)
        .unwrap();
    assert!(complete.head_has_unsupported_checkout_path);
    assert_eq!(complete.completeness, ChangedFileCompleteness::Complete);
    assert_eq!(complete.files()[0].path(), "readme.md");

    let partial = observation
        .observe_changed_files(head, middle, limits)
        .unwrap();
    assert!(partial.head_has_unsupported_checkout_path);
    assert_eq!(
        partial.completeness,
        ChangedFileCompleteness::Partial {
            projection_limited: false,
            paths_omitted: true,
            entries_omitted: false,
            rewrites_unresolved: false,
        }
    );
    assert_eq!(partial.total, Some(3));
    assert_eq!(partial.omitted, Some(2));
    assert_eq!(partial.files().len(), 1);
    assert_eq!(partial.files()[0].path(), "readme.md");

    let pair = observation.observe_commit_pair(head, middle).unwrap();
    assert_eq!(
        observation
            .walk_verified_tree(
                pair.head_tree,
                TreePaths::Strict,
                TreeDecodePolicy::OrdinaryAndSpecial,
            )
            .err(),
        Some("tree-path-alias")
    );
}

#[test]
fn changed_file_line_counts_match_git_numstat_for_text() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    let repeated_base = "same\n".repeat(200);
    let mut repeated_head = String::new();
    for index in 0..200 {
        if matches!(index, 10 | 11 | 150) {
            repeated_head.push_str("different\n");
        } else {
            repeated_head.push_str("same\n");
        }
    }
    let mut scattered_base = String::new();
    let mut scattered_head = String::new();
    for index in 0..2000 {
        let line = format!("line {index}\n");
        scattered_base.push_str(&line);
        if index % 50 == 0 {
            scattered_head.push_str(&format!("edited {index}\n"));
        } else {
            scattered_head.push_str(&line);
        }
    }

    write_bytes(&root, "text/modified.txt", b"one\ntwo\nthree\n");
    write_bytes(&root, "text/repeated.txt", repeated_base.as_bytes());
    write_bytes(&root, "text/scattered.txt", scattered_base.as_bytes());
    write_bytes(&root, "text/crlf.txt", b"a\r\nb\r\nc\r\n");
    write_bytes(&root, "text/nonl_added.txt", b"x\ny\nz");
    write_bytes(&root, "text/nonl_removed.txt", b"x\ny\nz\n");
    write_bytes(&root, "text/deleted.txt", b"gone1\ngone2\ngone3\n");
    git(
        &root,
        &[
            "add",
            "--",
            "text/modified.txt",
            "text/repeated.txt",
            "text/scattered.txt",
            "text/crlf.txt",
            "text/nonl_added.txt",
            "text/nonl_removed.txt",
            "text/deleted.txt",
        ],
    );
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    write_bytes(&root, "text/modified.txt", b"one\nTWO\nthree\nfour\n");
    write_bytes(&root, "text/repeated.txt", repeated_head.as_bytes());
    write_bytes(&root, "text/scattered.txt", scattered_head.as_bytes());
    write_bytes(&root, "text/crlf.txt", b"a\nb\nc\n");
    write_bytes(&root, "text/nonl_added.txt", b"x\ny\nz\n");
    write_bytes(&root, "text/nonl_removed.txt", b"x\ny\nz");
    write_bytes(&root, "text/added.txt", b"new1\nnew2\n");
    write_bytes(&root, "text/empty_added.txt", b"");
    fs::remove_file(root.join("text/deleted.txt")).unwrap();
    git(
        &root,
        &[
            "add",
            "--",
            "text/modified.txt",
            "text/repeated.txt",
            "text/scattered.txt",
            "text/crlf.txt",
            "text/nonl_added.txt",
            "text/nonl_removed.txt",
            "text/added.txt",
            "text/empty_added.txt",
            "text/deleted.txt",
        ],
    );
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let expected = numstat_oracle(&root, &base, &head, "--no-renames");
    let _hook = OptionalStatsHook::pinned();
    let actual =
        counts_only(observed(&root, &base, &head, 4 * 1024 * 1024, 10 * 1024 * 1024).unwrap());
    assert_eq!(actual, expected);
    assert_eq!(actual.len(), 9);
    assert_eq!(actual["text/modified.txt"], (Some(2), Some(1), Some(false)));
    assert_eq!(actual["text/crlf.txt"], (Some(3), Some(3), Some(false)));
    assert_eq!(actual["text/added.txt"], (Some(2), Some(0), Some(false)));
    assert_eq!(actual["text/deleted.txt"], (Some(0), Some(3), Some(false)));
    assert_eq!(
        actual["text/empty_added.txt"],
        (Some(0), Some(0), Some(false))
    );
}

#[test]
fn changed_file_binary_rows_match_git_numstat() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    let mut nul_7999 = vec![b'a'; 7999];
    nul_7999.extend_from_slice(b"\0\n");
    let mut nul_8000 = vec![b'a'; 8000];
    nul_8000.extend_from_slice(b"\0\n");
    let mut mod_7999_old = vec![b'a'; 7999];
    mod_7999_old.extend_from_slice(b"b\n");
    let mut mod_8000_old = vec![b'a'; 8000];
    mod_8000_old.extend_from_slice(b"b\n");

    write_bytes(&root, "bin/mod_7999.dat", &mod_7999_old);
    write_bytes(&root, "bin/mod_8000.dat", &mod_8000_old);
    write_bytes(&root, "bin/text_to_binary.dat", b"plain\n");
    write_bytes(&root, "bin/binary_to_text.dat", b"bi\0nary\n");
    write_bytes(&root, "bin/deleted_binary.dat", &[0, 9, 9]);
    git(
        &root,
        &[
            "add",
            "--",
            "bin/mod_7999.dat",
            "bin/mod_8000.dat",
            "bin/text_to_binary.dat",
            "bin/binary_to_text.dat",
            "bin/deleted_binary.dat",
        ],
    );
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    write_bytes(&root, "bin/nul_7999_added.dat", &nul_7999);
    write_bytes(&root, "bin/nul_8000_added.dat", &nul_8000);
    write_bytes(&root, "bin/mod_7999.dat", &nul_7999);
    write_bytes(&root, "bin/mod_8000.dat", &nul_8000);
    write_bytes(&root, "bin/text_to_binary.dat", b"bi\0nary\n");
    write_bytes(&root, "bin/binary_to_text.dat", b"plain2\n");
    write_bytes(&root, "bin/added_binary.dat", &[0, 1, 2]);
    fs::remove_file(root.join("bin/deleted_binary.dat")).unwrap();
    git(
        &root,
        &[
            "add",
            "--",
            "bin/nul_7999_added.dat",
            "bin/nul_8000_added.dat",
            "bin/mod_7999.dat",
            "bin/mod_8000.dat",
            "bin/text_to_binary.dat",
            "bin/binary_to_text.dat",
            "bin/added_binary.dat",
            "bin/deleted_binary.dat",
        ],
    );
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let expected = numstat_oracle(&root, &base, &head, "--no-renames");
    let _hook = OptionalStatsHook::pinned();
    let actual =
        counts_only(observed(&root, &base, &head, 4 * 1024 * 1024, 10 * 1024 * 1024).unwrap());
    assert_eq!(actual, expected);
    assert_eq!(actual["bin/nul_7999_added.dat"], (None, None, Some(true)));
    assert_eq!(
        actual["bin/nul_8000_added.dat"],
        (Some(1), Some(0), Some(false))
    );
    assert_eq!(actual["bin/mod_7999.dat"], (None, None, Some(true)));
    assert_eq!(actual["bin/mod_8000.dat"], (Some(1), Some(1), Some(false)));
    assert_eq!(actual["bin/text_to_binary.dat"], (None, None, Some(true)));
    assert_eq!(actual["bin/binary_to_text.dat"], (None, None, Some(true)));
    assert_eq!(actual["bin/added_binary.dat"], (None, None, Some(true)));
    assert_eq!(actual["bin/deleted_binary.dat"], (None, None, Some(true)));
}

#[test]
fn changed_file_identical_blob_rows_match_git_numstat() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    write_bytes(&root, "modes/text.txt", b"t1\nt2\n");
    write_bytes(&root, "modes/bin.dat", b"b\0in\n");
    write_bytes(&root, "renames/text_old.txt", b"r1\nr2\nr3\n");
    write_bytes(&root, "renames/bin_old.dat", &[0, 1, 2, 3, 255]);
    write_bytes(
        &root,
        "renames/edited_old.txt",
        b"e1\ne2\ne3\ne4\ne5\ne6\ne7\ne8\n",
    );
    git(
        &root,
        &[
            "add",
            "--",
            "modes/text.txt",
            "modes/bin.dat",
            "renames/text_old.txt",
            "renames/bin_old.dat",
            "renames/edited_old.txt",
        ],
    );
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    git(
        &root,
        &[
            "update-index",
            "--chmod=+x",
            "modes/text.txt",
            "modes/bin.dat",
        ],
    );
    git(
        &root,
        &["mv", "renames/text_old.txt", "renames/text_new.txt"],
    );
    git(&root, &["mv", "renames/bin_old.dat", "renames/bin_new.dat"]);
    git(
        &root,
        &["mv", "renames/edited_old.txt", "renames/edited_new.txt"],
    );
    write_bytes(
        &root,
        "renames/edited_new.txt",
        b"e1\ne2\ne3\nchanged\ne5\ne6\ne7\ne8\n",
    );
    git(&root, &["add", "--", "renames/edited_new.txt"]);
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let expected = numstat_oracle(&root, &base, &head, "-M100%");
    let rows = observed(&root, &base, &head, 4 * 1024 * 1024, 10 * 1024 * 1024).unwrap();
    let actual = counts_only(rows.clone());
    assert_eq!(actual, expected);
    assert_eq!(
        rows["modes/text.txt"],
        (ChangedFileKind::Modified, (Some(0), Some(0), Some(false)))
    );
    assert_eq!(
        rows["modes/bin.dat"],
        (ChangedFileKind::Modified, (None, None, Some(true)))
    );
    assert_eq!(
        rows["renames/text_new.txt"],
        (ChangedFileKind::Rewrite, (Some(0), Some(0), Some(false)))
    );
    assert_eq!(
        rows["renames/bin_new.dat"],
        (ChangedFileKind::Rewrite, (None, None, Some(true)))
    );
    assert_eq!(
        rows["renames/edited_old.txt"],
        (ChangedFileKind::Deleted, (Some(0), Some(8), Some(false)))
    );
    assert_eq!(
        rows["renames/edited_new.txt"],
        (ChangedFileKind::Added, (Some(8), Some(0), Some(false)))
    );
}

#[test]
fn removed_link_keeps_other_rows_and_counts_the_link() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    write_bytes(&root, "link-target.tmp", b"targets/a");
    let link_blob = git(&root, &["hash-object", "-w", "link-target.tmp"]);
    fs::remove_file(root.join("link-target.tmp")).unwrap();
    let link_entry = format!("120000,{link_blob},links/current");
    git(
        &root,
        &["update-index", "--add", "--cacheinfo", link_entry.as_str()],
    );
    write_bytes(&root, "tracked.txt", b"base\n");
    git(&root, &["add", "--", "tracked.txt"]);
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    git(&root, &["update-index", "--force-remove", "links/current"]);
    write_bytes(&root, "tracked.txt", b"head\n");
    git(&root, &["add", "--", "tracked.txt"]);
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let summary = observe_summary(&root, &base, &head, ObserveBudget::standard()).unwrap();
    assert_eq!(
        summary.completeness,
        ChangedFileCompleteness::Partial {
            projection_limited: false,
            paths_omitted: false,
            entries_omitted: true,
            rewrites_unresolved: false,
        }
    );
    assert_eq!(summary.total, Some(2));
    assert_eq!(summary.omitted, Some(1));
    assert_eq!(summary.rows.len(), 1);
    assert_eq!(
        summary.rows["tracked.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
    assert!(summary.parent_has_special_entries);
    assert!(!summary.head_has_special_entries);
    assert!(
        !summary
            .rows
            .keys()
            .any(|path| path.contains("links/current"))
    );
}

#[test]
fn changed_file_pair_over_the_diff_byte_cap_is_unmeasured_but_projected() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    let mut big_a_old = String::new();
    let mut big_a_new = String::new();
    for index in 0..11_000 {
        let line = format!("{index:0>99}\n");
        big_a_old.push_str(&line);
        if index == 5 {
            big_a_new.push_str(&format!("{}\n", "y".repeat(99)));
        } else {
            big_a_new.push_str(&line);
        }
    }
    let mut big_b_old = String::new();
    let mut big_b_new = String::new();
    for index in 0..26_000 {
        let line = format!("{index:0>99}\n");
        big_b_old.push_str(&line);
        if index == 10 {
            big_b_new.push_str(&format!("{}\n", "z".repeat(99)));
        } else {
            big_b_new.push_str(&line);
        }
    }
    write_bytes(&root, "big/a.txt", big_a_old.as_bytes());
    write_bytes(&root, "big/b.txt", big_b_old.as_bytes());
    write_bytes(&root, "big/small.txt", b"s1\ns2\n");
    git(
        &root,
        &["add", "--", "big/a.txt", "big/b.txt", "big/small.txt"],
    );
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    write_bytes(&root, "big/a.txt", big_a_new.as_bytes());
    write_bytes(&root, "big/b.txt", big_b_new.as_bytes());
    write_bytes(&root, "big/small.txt", b"s1\nS2\n");
    git(
        &root,
        &["add", "--", "big/a.txt", "big/b.txt", "big/small.txt"],
    );
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let _hook = OptionalStatsHook::pinned();
    let rows = observed(&root, &base, &head, 32 * 1024 * 1024, 256 * 1024 * 1024).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows["big/a.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
    assert_eq!(
        rows["big/b.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
    assert_eq!(
        rows["big/small.txt"],
        (ChangedFileKind::Modified, (Some(1), Some(1), Some(false)))
    );
}

#[test]
fn changed_file_pair_at_and_over_the_line_cap() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    let mut at_cap_old = String::new();
    let mut at_cap_new = String::new();
    for index in 0..100_000 {
        let line = format!("{index}\n");
        at_cap_old.push_str(&line);
        if index == 5 || index == 50_000 {
            at_cap_new.push_str("edited\n");
        } else {
            at_cap_new.push_str(&line);
        }
    }
    let mut over_cap_old = String::new();
    let mut over_cap_new = String::new();
    for index in 0..100_001 {
        let line = format!("{index}\n");
        over_cap_old.push_str(&line);
        if index == 6 {
            over_cap_new.push_str("edited\n");
        } else {
            over_cap_new.push_str(&line);
        }
    }
    write_bytes(&root, "lines/at_cap.txt", at_cap_old.as_bytes());
    write_bytes(&root, "lines/over_cap.txt", over_cap_old.as_bytes());
    git(
        &root,
        &["add", "--", "lines/at_cap.txt", "lines/over_cap.txt"],
    );
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    write_bytes(&root, "lines/at_cap.txt", at_cap_new.as_bytes());
    write_bytes(&root, "lines/over_cap.txt", over_cap_new.as_bytes());
    git(
        &root,
        &["add", "--", "lines/at_cap.txt", "lines/over_cap.txt"],
    );
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let _hook = OptionalStatsHook::pinned();
    let rows = observed(&root, &base, &head, 32 * 1024 * 1024, 256 * 1024 * 1024).unwrap();
    let expected = numstat_oracle(&root, &base, &head, "--no-renames");
    let at_cap = rows["lines/at_cap.txt"];
    assert_eq!(at_cap.0, ChangedFileKind::Modified);
    assert_eq!(at_cap.1, expected["lines/at_cap.txt"]);
    assert_eq!(
        rows["lines/over_cap.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
}

#[test]
fn changed_file_large_added_text_file_is_counted_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    write_bytes(&root, "large/base.txt", b"base\n");
    git(&root, &["add", "--", "large/base.txt"]);
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    let mut large = String::new();
    for index in 0..400_000 {
        large.push_str(&format!("{index}\n"));
    }
    write_bytes(&root, "large/added.txt", large.as_bytes());
    git(&root, &["add", "--", "large/added.txt"]);
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let rows = observed(&root, &base, &head, 32 * 1024 * 1024, 256 * 1024 * 1024).unwrap();
    let expected = numstat_oracle(&root, &base, &head, "--no-renames");
    assert_eq!(rows["large/added.txt"].1, expected["large/added.txt"]);
    assert_eq!(
        rows["large/added.txt"],
        (
            ChangedFileKind::Added,
            (Some(400_000), Some(0), Some(false))
        )
    );
}

#[test]
fn oversized_blob_still_withholds_the_observation() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    write_bytes(&root, "huge/note.txt", b"small\n");
    git(&root, &["add", "--", "huge/note.txt"]);
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    let oversized = vec![b'a'; 8 * 1024 * 1024 + 1];
    write_bytes(&root, "huge/blob.txt", &oversized);
    git(&root, &["add", "--", "huge/blob.txt"]);
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    assert_eq!(
        observed(&root, &base, &head, 32 * 1024 * 1024, 256 * 1024 * 1024).err(),
        Some(ChangedFilesError::Budget("declared-size-cap"))
    );
}

#[test]
fn many_changed_files_with_a_small_memory_budget_still_project_unmeasured_rows() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    let mut old = String::new();
    let mut new = String::new();
    for _ in 0..400 {
        old.push_str("a\n");
        new.push_str("b\n");
    }
    let old = old.into_bytes();
    let new = new.into_bytes();
    const FILE_COUNT: usize = 1200;
    for index in 0..FILE_COUNT {
        write_bytes(&root, &format!("files/{index:03}.txt"), &old);
    }
    git(&root, &["add", "--", "files"]);
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    for index in 0..FILE_COUNT {
        write_bytes(&root, &format!("files/{index:03}.txt"), &new);
    }
    git(&root, &["add", "--", "files"]);
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let limits = ChangedFileLimits {
        rows: 100,
        path_bytes: 100 * 1024,
    };
    let base_used = {
        let interrupted = AtomicBool::new(false);
        let memory = MemoryBudget::new(32 * 1024 * 1024);
        let mut observation = Observation::open(
            &root,
            Instant::now() + Duration::from_secs(60),
            &interrupted,
            32 * 1024 * 1024,
            256 * 1024 * 1024,
            &memory,
        )
        .unwrap();
        let pair = observation
            .observe_commit_pair(
                exact_oid(head.as_bytes()).unwrap(),
                exact_oid(base.as_bytes()).unwrap(),
            )
            .unwrap();
        let old_tree = observation
            .walk_verified_tree(
                pair.parent_tree,
                TreePaths::ChangedFiles,
                TreeDecodePolicy::OrdinaryAndSpecial,
            )
            .unwrap();
        let new_tree = observation
            .walk_verified_tree(
                pair.head_tree,
                TreePaths::ChangedFiles,
                TreeDecodePolicy::OrdinaryAndSpecial,
            )
            .unwrap();
        let (mut changes, _table) =
            super::reserve_table(old_tree.files() + new_tree.files(), &mut observation.work)
                .unwrap();
        let _rewrites =
            super::collect(&old_tree, &new_tree, &mut changes, &mut observation.work).unwrap();
        assert_eq!(changes.len(), FILE_COUNT);
        memory.limit() - memory.remaining()
    };
    let project_rows = limits.rows.min(super::MAX_ROWS).min(FILE_COUNT);
    let headroom = project_rows * std::mem::size_of::<super::ChangedFile<'static>>() + 6 * 1024;
    let memory_bytes = base_used + headroom;

    let rows = observed_with(
        &root,
        &base,
        &head,
        32 * 1024 * 1024,
        memory_bytes,
        256 * 1024 * 1024,
        limits,
    )
    .unwrap();
    let expected: Vec<String> = (0..project_rows)
        .map(|index| format!("files/{index:03}.txt"))
        .collect();
    let actual: Vec<String> = rows.keys().cloned().collect();
    assert_eq!(actual, expected);
    assert_eq!(rows.len(), project_rows);
    assert!(rows.values().all(|(kind, counts)| {
        *kind == ChangedFileKind::Modified && *counts == (None, None, None)
    }));
}

#[test]
fn low_remaining_work_still_measures_inline_added_without_spending_shared_work() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    write_bytes(&root, "base.txt", b"base\n");
    git(&root, &["add", "--", "base.txt"]);
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    let big = vec![b'a'; 8 * 1024 * 1024];
    write_bytes(&root, "big.txt", &big);
    git(&root, &["add", "--", "big.txt"]);
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let interrupted = AtomicBool::new(false);
    let memory = MemoryBudget::new(16 * 1024 * 1024);
    let mut observation = Observation::open(
        &root,
        Instant::now() + Duration::from_secs(60),
        &interrupted,
        32 * 1024 * 1024,
        20 * 1024 * 1024,
        &memory,
    )
    .unwrap();
    let changed = observation
        .observe_changed_files(
            exact_oid(head.as_bytes()).unwrap(),
            exact_oid(base.as_bytes()).unwrap(),
            ChangedFileLimits {
                rows: 100,
                path_bytes: 100 * 1024,
            },
        )
        .unwrap();
    let rows: ObservedRows = changed
        .files()
        .iter()
        .map(|file| {
            (
                file.path().to_owned(),
                (file.kind, (file.additions, file.deletions, file.is_binary)),
            )
        })
        .collect();
    assert_eq!(
        rows["big.txt"],
        (ChangedFileKind::Added, (Some(1), Some(0), Some(false)))
    );
    drop(changed);
    assert!(observation.work.charge(1).is_ok());
}

#[test]
fn two_mib_old_and_larger_new_blob_verify_under_a_tight_memory_budget() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    let old = vec![b'a'; 2 * 1024 * 1024];
    write_bytes(&root, "large.txt", &old);
    git(&root, &["add", "--", "large.txt"]);
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    let new = vec![b'b'; 3 * 1024 * 1024];
    write_bytes(&root, "large.txt", &new);
    git(&root, &["add", "--", "large.txt"]);
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let rows = observed_with(
        &root,
        &base,
        &head,
        16 * 1024 * 1024,
        5 * 1024 * 1024,
        64 * 1024 * 1024,
        ChangedFileLimits {
            rows: 100,
            path_bytes: 100 * 1024,
        },
    )
    .unwrap();
    assert_eq!(
        rows["large.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
}

#[test]
fn oversized_text_pairs_leave_later_rows_measured() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    write_bytes(&root, "a.txt", b"0123456789");
    write_bytes(&root, "b.txt", b"abcdefghij");
    write_bytes(&root, "c.txt", b"x\n");
    git(&root, &["add", "--", "a.txt", "b.txt", "c.txt"]);
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    let big_a = vec![b'a'; 8 * 1024 * 1024];
    let big_b = vec![b'b'; 8 * 1024 * 1024 - 20];
    write_bytes(&root, "a.txt", &big_a);
    write_bytes(&root, "b.txt", &big_b);
    write_bytes(&root, "c.txt", b"y\n");
    git(&root, &["add", "--", "a.txt", "b.txt", "c.txt"]);
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let _hook = OptionalStatsHook::pinned();
    let rows = observed(&root, &base, &head, 32 * 1024 * 1024, 256 * 1024 * 1024).unwrap();
    assert_eq!(
        rows["a.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
    assert_eq!(
        rows["b.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
    assert_eq!(
        rows["c.txt"],
        (ChangedFileKind::Modified, (Some(1), Some(1), Some(false)))
    );
}

#[test]
fn oversized_binary_old_to_small_text_new_reports_binary() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    let mut binary = vec![b'a'; 3 * 1024 * 1024];
    binary[0] = 0;
    write_bytes(&root, "big_new.bin", b"small\n");
    write_bytes(&root, "big_old.bin", &binary);
    git(&root, &["add", "--", "big_new.bin", "big_old.bin"]);
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    write_bytes(&root, "big_new.bin", &binary);
    write_bytes(&root, "big_old.bin", b"small\n");
    git(&root, &["add", "--", "big_new.bin", "big_old.bin"]);
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let rows = observed(&root, &base, &head, 32 * 1024 * 1024, 256 * 1024 * 1024).unwrap();
    assert_eq!(
        rows["big_new.bin"],
        (ChangedFileKind::Modified, (None, None, Some(true)))
    );
    assert_eq!(
        rows["big_old.bin"],
        (ChangedFileKind::Modified, (None, None, Some(true)))
    );
}

#[test]
fn rows_beyond_the_path_bytes_limit_are_not_measured() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    let old = vec![b'a'; 200 * 1024];
    let new = vec![b'b'; 200 * 1024];
    for index in 0..10 {
        write_bytes(&root, &format!("files/{index}.txt"), &old);
    }
    git(&root, &["add", "--", "files"]);
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    for index in 0..10 {
        write_bytes(&root, &format!("files/{index}.txt"), &new);
    }
    git(&root, &["add", "--", "files"]);
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let _hook = OptionalStatsHook::pinned();
    let rows = observed_with(
        &root,
        &base,
        &head,
        32 * 1024 * 1024,
        32 * 1024 * 1024,
        10 * 1024 * 1024,
        ChangedFileLimits {
            rows: 100,
            path_bytes: 1,
        },
    )
    .unwrap();
    assert!(rows.is_empty());
    assert_eq!(super::optional_stats_test_hook::queued_candidates(), 0);
    assert_eq!(super::optional_stats_test_hook::inline_measured(), 0);
}

#[test]
fn unprojectable_large_paths_do_not_consume_the_measurement_budget() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    write_bytes(&root, "base.txt", b"base\n");
    git(&root, &["add", "--", "base.txt"]);
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    let large = vec![b'a'; 2 * 1024 * 1024];
    for index in 0..9 {
        write_bytes(&root, &format!("bad path/{index}.bin"), &large);
    }
    write_bytes(&root, "zz_added.txt", b"one\ntwo\n");
    git(&root, &["add", "--", "bad path", "zz_added.txt"]);
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let _hook = OptionalStatsHook::pinned();
    let rows = observed_with(
        &root,
        &base,
        &head,
        32 * 1024 * 1024,
        32 * 1024 * 1024,
        256 * 1024 * 1024,
        ChangedFileLimits {
            rows: 100,
            path_bytes: 100 * 1024,
        },
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows["zz_added.txt"],
        (ChangedFileKind::Added, (Some(2), Some(0), Some(false)))
    );
    assert_eq!(super::optional_stats_test_hook::queued_candidates(), 0);
    assert_eq!(super::optional_stats_test_hook::inline_measured(), 1);
}

#[test]
fn added_large_files_succeed_without_stats_spending_shared_work() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    write_bytes(&root, "base.txt", b"base\n");
    git(&root, &["add", "--", "base.txt"]);
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    let six_mib = vec![b'a'; 6 * 1024 * 1024];
    let four_mib = vec![b'b'; 4 * 1024 * 1024];
    write_bytes(&root, "a.txt", &six_mib);
    write_bytes(&root, "b.txt", &four_mib);
    git(&root, &["add", "--", "a.txt", "b.txt"]);
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let limits = ChangedFileLimits {
        rows: 100,
        path_bytes: 100 * 1024,
    };
    const HUGE_WORK: usize = 256 * 1024 * 1024;
    let (_, baseline_remaining) = observed_with_work(
        &root,
        &base,
        &head,
        ObserveOptions::new(32 * 1024 * 1024, 32 * 1024 * 1024, HUGE_WORK, limits, false),
    )
    .unwrap();
    let baseline_spent = HUGE_WORK - baseline_remaining.unwrap();
    let work_units = baseline_spent + 4 * 1024 * 1024;
    let (unmeasured_rows, unmeasured_remaining) = observed_with_work(
        &root,
        &base,
        &head,
        ObserveOptions::new(
            32 * 1024 * 1024,
            32 * 1024 * 1024,
            work_units,
            limits,
            false,
        ),
    )
    .unwrap();
    let (measured_rows, measured_remaining) = observed_with_work(
        &root,
        &base,
        &head,
        ObserveOptions::new(32 * 1024 * 1024, 32 * 1024 * 1024, work_units, limits, true),
    )
    .unwrap();
    assert_eq!(measured_remaining, unmeasured_remaining);
    assert_eq!(measured_remaining, Some(4 * 1024 * 1024));
    assert_eq!(shapes_only(&measured_rows), shapes_only(&unmeasured_rows));
    assert_eq!(
        measured_rows["a.txt"],
        (ChangedFileKind::Added, (Some(1), Some(0), Some(false)))
    );
    assert_eq!(
        measured_rows["b.txt"],
        (ChangedFileKind::Added, (Some(1), Some(0), Some(false)))
    );
    assert_eq!(
        unmeasured_rows["a.txt"],
        (ChangedFileKind::Added, (None, None, None))
    );
}

#[test]
fn measurement_preserves_shared_budgets_for_measurable_pairs() {
    let (_dir, root, base, head) = measurable_pair_repo();
    let limits = ChangedFileLimits {
        rows: 100,
        path_bytes: 100 * 1024,
    };
    let read_bytes = 4 * 1024 * 1024;
    let memory_bytes = 16 * 1024 * 1024;
    let work_units = 32 * 1024 * 1024;
    let _hook = OptionalStatsHook::pinned();
    let measured = observed_with_budgets(
        &root,
        &base,
        &head,
        ObserveOptions::new(read_bytes, memory_bytes, work_units, limits, true),
    )
    .unwrap();
    let unmeasured = observed_with_budgets(
        &root,
        &base,
        &head,
        ObserveOptions::new(read_bytes, memory_bytes, work_units, limits, false),
    )
    .unwrap();
    assert_eq!(shapes_only(&measured.rows), shapes_only(&unmeasured.rows));
    assert_eq!(measured.work_remaining, unmeasured.work_remaining);
    assert!(measured.work_remaining.is_some());
    assert_eq!(measured.read_remaining, unmeasured.read_remaining);
    assert_eq!(measured.memory_remaining, unmeasured.memory_remaining);
    assert_eq!(
        measured.rows["keep.txt"],
        (ChangedFileKind::Modified, (Some(2), Some(1), Some(false)))
    );
    assert_eq!(
        unmeasured.rows["keep.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
    assert_eq!(
        measured.rows["added.txt"],
        (ChangedFileKind::Added, (Some(2), Some(0), Some(false)))
    );
    assert_eq!(
        measured.rows["drop.txt"],
        (ChangedFileKind::Deleted, (Some(0), Some(1), Some(false)))
    );
    assert_eq!(
        measured.rows["bin.dat"],
        (ChangedFileKind::Modified, (None, None, Some(true)))
    );
    assert!(
        unmeasured
            .rows
            .values()
            .all(|(_, counts)| *counts == (None, None, None))
    );
}

#[test]
fn expired_or_nearly_expired_deadline_skips_optional_pairs_without_error() {
    let (_dir, root, base, head) = measurable_pair_repo();
    let limits = ChangedFileLimits {
        rows: 100,
        path_bytes: 100 * 1024,
    };
    let reference = observed_with_budgets(
        &root,
        &base,
        &head,
        ObserveOptions::new(
            4 * 1024 * 1024,
            16 * 1024 * 1024,
            32 * 1024 * 1024,
            limits,
            false,
        ),
    )
    .unwrap();
    let interrupted = AtomicBool::new(false);
    let memory = MemoryBudget::new(16 * 1024 * 1024);
    let deadline = Instant::now() + Duration::from_secs(60);
    let head = exact_oid(head.as_bytes()).unwrap();
    let base = exact_oid(base.as_bytes()).unwrap();
    let _hook = OptionalStatsHook::pinned();
    for clock in [
        deadline + Duration::from_secs(1),
        deadline - Duration::from_millis(500),
    ] {
        let mut observation = Observation::open(
            &root,
            deadline,
            &interrupted,
            4 * 1024 * 1024,
            32 * 1024 * 1024,
            &memory,
        )
        .unwrap();
        super::optional_stats_test_hook::set_clock(Some(clock), Duration::ZERO);
        let result = observation.observe_changed_files(head, base, limits);
        let changed = result.unwrap();
        let rows = rows_from(&changed);
        assert_eq!(shapes_only(&rows), shapes_only(&reference.rows));
        assert_eq!(
            rows["keep.txt"],
            (ChangedFileKind::Modified, (None, None, None))
        );
        assert_eq!(
            rows["added.txt"],
            (ChangedFileKind::Added, (Some(2), Some(0), Some(false)))
        );
    }
}

#[test]
fn injected_optional_stats_failure_leaves_pairs_unmeasured_and_observation_ok() {
    let (_dir, root, base, head) = measurable_pair_repo();
    let limits = ChangedFileLimits {
        rows: 100,
        path_bytes: 100 * 1024,
    };
    let interrupted = AtomicBool::new(false);
    let memory = MemoryBudget::new(16 * 1024 * 1024);
    let mut observation = Observation::open(
        &root,
        Instant::now() + Duration::from_secs(60),
        &interrupted,
        4 * 1024 * 1024,
        32 * 1024 * 1024,
        &memory,
    )
    .unwrap();
    let head = exact_oid(head.as_bytes()).unwrap();
    let base = exact_oid(base.as_bytes()).unwrap();
    let _hook = OptionalStatsHook::failing();
    let result = observation.observe_changed_files(head, base, limits);
    let changed = result.unwrap();
    let rows = rows_from(&changed);
    assert_eq!(
        rows["keep.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
    assert_eq!(
        rows["added.txt"],
        (ChangedFileKind::Added, (Some(2), Some(0), Some(false)))
    );
}

#[test]
fn empty_to_text_and_text_to_empty_pairs_match_git_numstat() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    write_bytes(&root, "empty_to_text.txt", b"");
    write_bytes(&root, "text_to_empty.txt", b"one\ntwo\nthree\n");
    git(
        &root,
        &["add", "--", "empty_to_text.txt", "text_to_empty.txt"],
    );
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    write_bytes(&root, "empty_to_text.txt", b"hello\nworld\n");
    write_bytes(&root, "text_to_empty.txt", b"");
    git(
        &root,
        &["add", "--", "empty_to_text.txt", "text_to_empty.txt"],
    );
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let expected = numstat_oracle(&root, &base, &head, "--no-renames");
    let _hook = OptionalStatsHook::pinned();
    let actual = observed(&root, &base, &head, 4 * 1024 * 1024, 10 * 1024 * 1024).unwrap();
    assert_eq!(counts_only(actual.clone()), expected);
    assert_eq!(
        actual["empty_to_text.txt"],
        (ChangedFileKind::Modified, (Some(2), Some(0), Some(false)))
    );
    assert_eq!(
        actual["text_to_empty.txt"],
        (ChangedFileKind::Modified, (Some(0), Some(3), Some(false)))
    );
}

#[test]
fn optional_stats_slice_expiry_leaves_remaining_pairs_unmeasured_with_ok_rows() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    write_bytes(&root, "a.txt", b"one\ntwo\n");
    write_bytes(&root, "b.txt", b"x\ny\nz\n");
    write_bytes(&root, "c.txt", b"c1\nc2\n");
    git(&root, &["add", "--", "a.txt", "b.txt", "c.txt"]);
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    write_bytes(&root, "a.txt", b"one\nTWO\nthree\n");
    write_bytes(&root, "b.txt", b"x\ny\nz\nw\n");
    write_bytes(&root, "c.txt", b"c1\nC2\n");
    git(&root, &["add", "--", "a.txt", "b.txt", "c.txt"]);
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);
    let expected = numstat_oracle(&root, &base, &head, "--no-renames");

    let _hook = OptionalStatsHook::pinned();
    super::optional_stats_test_hook::set_slice(None);
    super::optional_stats_test_hook::set_clock(
        Some(Instant::now() + Duration::from_secs(50)),
        Duration::from_millis(40),
    );
    let rows = observed(&root, &base, &head, 4 * 1024 * 1024, 10 * 1024 * 1024).unwrap();
    assert_eq!(rows["a.txt"].1, expected["a.txt"]);
    assert_eq!(rows["b.txt"].1, expected["b.txt"]);
    assert_eq!(
        rows["c.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
}

#[test]
fn expired_detached_slice_deadline_stops_the_first_optional_read_without_spending_shared_work() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    write_bytes(&root, "pair.txt", b"one\ntwo\nthree\n");
    git(&root, &["add", "--", "pair.txt"]);
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    write_bytes(&root, "pair.txt", b"one\nTWO\nthree\nfour\n");
    git(&root, &["add", "--", "pair.txt"]);
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let limits = ChangedFileLimits {
        rows: 100,
        path_bytes: 100 * 1024,
    };
    let unmeasured = observed_with_budgets(
        &root,
        &base,
        &head,
        ObserveOptions::new(
            4 * 1024 * 1024,
            16 * 1024 * 1024,
            32 * 1024 * 1024,
            limits,
            false,
        ),
    )
    .unwrap();
    let _hook = OptionalStatsHook::pinned();
    let started = Instant::now().checked_sub(Duration::from_secs(10)).unwrap();
    super::optional_stats_test_hook::set_clock(Some(started), Duration::ZERO);
    super::optional_stats_test_hook::set_slice(Some(Duration::from_millis(1)));
    let measured = observed_with_budgets(
        &root,
        &base,
        &head,
        ObserveOptions::new(
            4 * 1024 * 1024,
            16 * 1024 * 1024,
            32 * 1024 * 1024,
            limits,
            true,
        ),
    )
    .unwrap();
    assert_eq!(shapes_only(&measured.rows), shapes_only(&unmeasured.rows));
    assert_eq!(
        measured.rows["pair.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
    assert_eq!(measured.work_remaining, unmeasured.work_remaining);
    assert!(measured.work_remaining.is_some());
}

#[test]
fn packed_modified_pairs_are_measured_with_counts_matching_git_numstat() {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);

    write_bytes(&root, "text/keep.txt", b"a\nb\nc\nd\n");
    write_bytes(&root, "text/other.txt", b"one\ntwo\nthree\n");
    git(&root, &["add", "--", "text"]);
    git(&root, &["commit", "--quiet", "-m", "base"]);
    let base = head_hex(&root);

    write_bytes(&root, "text/keep.txt", b"a\nB\nc\nd\ne\n");
    write_bytes(&root, "text/other.txt", b"one\n2\nthree\nfour\nfive\n");
    git(&root, &["add", "--", "text"]);
    git(&root, &["commit", "--quiet", "-m", "head"]);
    let head = head_hex(&root);

    let old_id = git(&root, &["rev-parse", &format!("{base}:text/keep.txt")]);
    let new_id = git(&root, &["rev-parse", &format!("{head}:text/keep.txt")]);
    git(&root, &["repack", "-a", "-d", "--quiet"]);
    git(&root, &["prune-packed"]);
    assert!(!loose_object_path(&root, &old_id).exists());
    assert!(!loose_object_path(&root, &new_id).exists());

    let expected = numstat_oracle(&root, &base, &head, "--no-renames");
    let _hook = OptionalStatsHook::pinned();
    let actual =
        counts_only(observed(&root, &base, &head, 4 * 1024 * 1024, 10 * 1024 * 1024).unwrap());
    assert_eq!(actual, expected);
    assert_eq!(actual["text/keep.txt"], (Some(2), Some(1), Some(false)));
}

#[derive(Clone)]
struct RawEntry {
    mode: &'static str,
    name: Vec<u8>,
    oid: [u8; 20],
}

impl RawEntry {
    fn new(mode: &'static str, name: &[u8], oid: &str) -> Self {
        let oid: [u8; 20] = hex::decode(oid).unwrap().try_into().unwrap();
        Self {
            mode,
            name: name.to_vec(),
            oid,
        }
    }
}

fn raw_entry_cmp(left: &RawEntry, right: &RawEntry) -> Ordering {
    let common = left.name.len().min(right.name.len());
    match left.name[..common].cmp(&right.name[..common]) {
        Ordering::Equal => {
            let left_next = left.name[common..]
                .first()
                .copied()
                .unwrap_or(if left.mode == "40000" { b'/' } else { 0 });
            let right_next = right.name[common..]
                .first()
                .copied()
                .unwrap_or(if right.mode == "40000" { b'/' } else { 0 });
            left_next.cmp(&right_next)
        }
        other => other,
    }
}

fn raw_tree_entries(root: &Path, entries: &[RawEntry]) -> String {
    let mut sorted = entries.to_vec();
    sorted.sort_by(raw_entry_cmp);
    let mut raw = Vec::new();
    for entry in &sorted {
        raw.extend_from_slice(entry.mode.as_bytes());
        raw.push(b' ');
        raw.extend_from_slice(&entry.name);
        raw.push(0);
        raw.extend_from_slice(&entry.oid);
    }
    // Git's own checks refuse some trees these tests need, such as a linked .gitignore.
    let output = git_with_input(
        root,
        &["hash-object", "--literally", "-t", "tree", "-w", "--stdin"],
        &raw,
    );
    String::from_utf8(output).unwrap().trim().to_owned()
}

fn commit_tree_oid(root: &Path, tree: &str, parent: Option<&str>, label: &str) -> String {
    let mut args = vec!["commit-tree", tree];
    if let Some(parent) = parent {
        args.push("-p");
        args.push(parent);
    }
    args.extend(["-m", label]);
    let output = git_with_input(root, &args, b"");
    String::from_utf8(output).unwrap().trim().to_owned()
}

/// Writes one tree object per directory for entries named by their full path.
fn raw_path_tree(root: &Path, entries: &[RawEntry]) -> String {
    let mut direct = Vec::new();
    let mut directories: BTreeMap<Vec<u8>, Vec<RawEntry>> = BTreeMap::new();
    for entry in entries {
        match entry.name.iter().position(|byte| *byte == b'/') {
            Some(at) => directories
                .entry(entry.name[..at].to_vec())
                .or_default()
                .push(RawEntry {
                    name: entry.name[at + 1..].to_vec(),
                    ..entry.clone()
                }),
            None => direct.push(entry.clone()),
        }
    }
    for (name, children) in directories {
        let tree = raw_path_tree(root, &children);
        direct.push(RawEntry::new("40000", &name, &tree));
    }
    raw_tree_entries(root, &direct)
}

fn commit_raw(root: &Path, label: &str, entries: &[RawEntry], parent: Option<&str>) -> String {
    let tree = raw_path_tree(root, entries);
    commit_tree_oid(root, &tree, parent, label)
}

fn write_blob(root: &Path, bytes: &[u8]) -> String {
    let output = git_with_input(root, &["hash-object", "-w", "--stdin"], bytes);
    String::from_utf8(output).unwrap().trim().to_owned()
}

fn missing_blob(root: &Path, bytes: &[u8]) -> String {
    let output = git_with_input(root, &["hash-object", "--stdin"], bytes);
    String::from_utf8(output).unwrap().trim().to_owned()
}

fn absent_commit(root: &Path, tag: &str) -> String {
    let empty_tree = raw_tree_entries(root, &[]);
    let raw = format!(
        "tree {empty_tree}\nauthor Fixture Operator <fixture@example.invalid> 0 +0000\ncommitter Fixture Operator <fixture@example.invalid> 0 +0000\n\nabsent {tag}\n"
    );
    let output = git_with_input(
        root,
        &["hash-object", "-t", "commit", "--stdin"],
        raw.as_bytes(),
    );
    String::from_utf8(output).unwrap().trim().to_owned()
}

fn present_commit(root: &Path, label: &str) -> String {
    let empty_tree = raw_tree_entries(root, &[]);
    commit_tree_oid(root, &empty_tree, None, label)
}

fn raw_repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = physical_root(&dir);
    init_repo(&root);
    (dir, root)
}

fn has_special(entries: &[RawEntry]) -> bool {
    entries
        .iter()
        .any(|entry| matches!(entry.mode, "120000" | "160000"))
}

#[derive(Clone, Copy)]
struct ObserveBudget {
    read_bytes: usize,
    memory_bytes: usize,
    work_units: usize,
    measured: bool,
}

impl ObserveBudget {
    fn standard() -> Self {
        Self {
            read_bytes: 16 * 1024 * 1024,
            memory_bytes: 32 * 1024 * 1024,
            work_units: 64 * 1024 * 1024,
            measured: false,
        }
    }

    fn metered() -> Self {
        Self {
            measured: true,
            ..Self::standard()
        }
    }
}

struct ChangedSummary {
    rows: ObservedRows,
    completeness: ChangedFileCompleteness,
    total: Option<usize>,
    omitted: Option<usize>,
    parent_has_special_entries: bool,
    head_has_special_entries: bool,
    has_ambiguous_special_entries: bool,
    has_opaque_policy_input: bool,
    head_has_unsupported_checkout_path: bool,
}

impl ChangedSummary {
    fn assert_partial_entries(&self, total: usize, omitted: usize) {
        assert_eq!(
            self.completeness,
            ChangedFileCompleteness::Partial {
                projection_limited: false,
                paths_omitted: false,
                entries_omitted: true,
                rewrites_unresolved: false,
            }
        );
        assert_eq!(self.total, Some(total));
        assert_eq!(self.omitted, Some(omitted));
        assert_eq!(self.rows.len().checked_add(omitted), Some(total));
        assert_eq!(total.checked_sub(omitted), Some(self.rows.len()));
    }
}

fn observe_summary(
    root: &Path,
    base: &str,
    head: &str,
    budget: ObserveBudget,
) -> Result<ChangedSummary, ChangedFilesError> {
    let interrupted = AtomicBool::new(false);
    let memory = MemoryBudget::new(budget.memory_bytes);
    let mut observation = Observation::open(
        root,
        Instant::now() + Duration::from_secs(60),
        &interrupted,
        budget.read_bytes,
        budget.work_units,
        &memory,
    )
    .unwrap();
    let head = exact_oid(head.as_bytes()).unwrap();
    let base = exact_oid(base.as_bytes()).unwrap();
    let limits = ChangedFileLimits {
        rows: 100,
        path_bytes: 100 * 1024,
    };
    let changed = if budget.measured {
        observation.observe_changed_files(head, base, limits)?
    } else {
        observation.observe_changed_files_unmeasured(head, base, limits)?
    };
    let rows = rows_from(&changed);
    Ok(ChangedSummary {
        rows,
        completeness: changed.completeness,
        total: changed.total,
        omitted: changed.omitted,
        parent_has_special_entries: changed.parent_has_special_entries,
        head_has_special_entries: changed.head_has_special_entries,
        has_ambiguous_special_entries: changed.has_ambiguous_special_entries,
        has_opaque_policy_input: changed.has_opaque_policy_input,
        head_has_unsupported_checkout_path: changed.head_has_unsupported_checkout_path,
    })
}

fn strict_walk_error(root: &Path, head: &str, base: &str, use_head: bool) -> Option<&'static str> {
    let interrupted = AtomicBool::new(false);
    let memory = MemoryBudget::new(16 * 1024 * 1024);
    let mut observation = Observation::open(
        root,
        Instant::now() + Duration::from_secs(60),
        &interrupted,
        8 * 1024 * 1024,
        32 * 1024 * 1024,
        &memory,
    )
    .unwrap();
    let pair = observation
        .observe_commit_pair(
            exact_oid(head.as_bytes()).unwrap(),
            exact_oid(base.as_bytes()).unwrap(),
        )
        .unwrap();
    let tree = if use_head {
        pair.head_tree
    } else {
        pair.parent_tree
    };
    observation
        .walk_verified_tree(
            tree,
            TreePaths::Strict,
            TreeDecodePolicy::OrdinaryAndSpecial,
        )
        .err()
}

fn object_read_result(root: &Path, oid: &str, kind: gix::objs::Kind) -> Result<(), &'static str> {
    let interrupted = AtomicBool::new(false);
    let memory = MemoryBudget::new(16 * 1024 * 1024);
    let mut observation = Observation::open(
        root,
        Instant::now() + Duration::from_secs(60),
        &interrupted,
        8 * 1024 * 1024,
        32 * 1024 * 1024,
        &memory,
    )
    .unwrap();
    observation
        .object(exact_oid(oid.as_bytes()).unwrap(), kind, 4096)
        .map(|_| ())
}

fn nested_directory_tree(root: &Path, components: &[&[u8]], leaf: &RawEntry) -> String {
    let mut tree = raw_tree_entries(root, std::slice::from_ref(leaf));
    for component in components.iter().rev() {
        let directory = RawEntry::new("40000", component, &tree);
        tree = raw_tree_entries(root, std::slice::from_ref(&directory));
    }
    tree
}

#[test]
fn unchanged_link_and_gitlink_are_not_changes() {
    let (_dir, root) = raw_repo();
    let old_blob = write_blob(&root, b"base\n");
    let new_blob = write_blob(&root, b"head\n");
    let link_oid = missing_blob(&root, b"targets/a");
    let gitlink_oid = absent_commit(&root, "unchanged-gitlink");
    assert!(!git_object_exists(&root, &link_oid));
    assert!(!git_object_exists(&root, &gitlink_oid));
    let base = commit_raw(
        &root,
        "unchanged-base",
        &[
            RawEntry::new("100644", b"tracked.txt", &old_blob),
            RawEntry::new("120000", b"links/current", &link_oid),
            RawEntry::new("160000", b"modules/sub", &gitlink_oid),
        ],
        None,
    );
    let head = commit_raw(
        &root,
        "unchanged-head",
        &[
            RawEntry::new("100644", b"tracked.txt", &new_blob),
            RawEntry::new("120000", b"links/current", &link_oid),
            RawEntry::new("160000", b"modules/sub", &gitlink_oid),
        ],
        Some(&base),
    );
    let summary = observe_summary(&root, &base, &head, ObserveBudget::standard()).unwrap();
    assert_eq!(summary.completeness, ChangedFileCompleteness::Complete);
    assert_eq!(summary.total, Some(1));
    assert_eq!(summary.omitted, Some(0));
    assert_eq!(summary.rows.len(), 1);
    assert_eq!(
        summary.rows["tracked.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
    assert!(summary.parent_has_special_entries);
    assert!(summary.head_has_special_entries);
    assert!(!summary.has_ambiguous_special_entries);
    assert!(!summary.has_opaque_policy_input);
    assert!(
        !summary
            .rows
            .keys()
            .any(|path| path.contains("links/current") || path.contains("modules/sub"))
    );
}

#[test]
fn special_add_change_remove_and_kind_changes_are_counted_not_shown() {
    let (_dir, root) = raw_repo();
    let tracked = write_blob(&root, b"tracked\n");
    let link_one = missing_blob(&root, b"targets/one");
    let link_two = missing_blob(&root, b"targets/two");
    let gitlink_one = absent_commit(&root, "one");
    let gitlink_two = absent_commit(&root, "two");
    let cases: [(&str, Vec<RawEntry>, Vec<RawEntry>); 7] = [
        (
            "link-add",
            vec![RawEntry::new("100644", b"tracked.txt", &tracked)],
            vec![
                RawEntry::new("100644", b"tracked.txt", &tracked),
                RawEntry::new("120000", b"links/current", &link_one),
            ],
        ),
        (
            "link-remove",
            vec![
                RawEntry::new("100644", b"tracked.txt", &tracked),
                RawEntry::new("120000", b"links/current", &link_one),
            ],
            vec![RawEntry::new("100644", b"tracked.txt", &tracked)],
        ),
        (
            "link-change",
            vec![
                RawEntry::new("100644", b"tracked.txt", &tracked),
                RawEntry::new("120000", b"links/current", &link_one),
            ],
            vec![
                RawEntry::new("100644", b"tracked.txt", &tracked),
                RawEntry::new("120000", b"links/current", &link_two),
            ],
        ),
        (
            "link-to-gitlink",
            vec![
                RawEntry::new("100644", b"tracked.txt", &tracked),
                RawEntry::new("120000", b"links/current", &link_one),
            ],
            vec![
                RawEntry::new("100644", b"tracked.txt", &tracked),
                RawEntry::new("160000", b"links/current", &gitlink_one),
            ],
        ),
        (
            "gitlink-add",
            vec![RawEntry::new("100644", b"tracked.txt", &tracked)],
            vec![
                RawEntry::new("100644", b"tracked.txt", &tracked),
                RawEntry::new("160000", b"modules/sub", &gitlink_one),
            ],
        ),
        (
            "gitlink-change",
            vec![
                RawEntry::new("100644", b"tracked.txt", &tracked),
                RawEntry::new("160000", b"modules/sub", &gitlink_one),
            ],
            vec![
                RawEntry::new("100644", b"tracked.txt", &tracked),
                RawEntry::new("160000", b"modules/sub", &gitlink_two),
            ],
        ),
        (
            "gitlink-remove",
            vec![
                RawEntry::new("100644", b"tracked.txt", &tracked),
                RawEntry::new("160000", b"modules/sub", &gitlink_one),
            ],
            vec![RawEntry::new("100644", b"tracked.txt", &tracked)],
        ),
    ];
    for (label, base_entries, head_entries) in cases {
        let base_has = has_special(&base_entries);
        let head_has = has_special(&head_entries);
        let base = commit_raw(&root, &format!("{label}-base"), &base_entries, None);
        let head = commit_raw(&root, &format!("{label}-head"), &head_entries, Some(&base));
        let summary = observe_summary(&root, &base, &head, ObserveBudget::standard()).unwrap();
        assert!(
            summary.rows.is_empty(),
            "scenario {label} must not publish a row"
        );
        summary.assert_partial_entries(1, 1);
        assert_eq!(summary.parent_has_special_entries, base_has, "{label}");
        assert_eq!(summary.head_has_special_entries, head_has, "{label}");
        assert!(!summary.has_ambiguous_special_entries, "{label}");
        assert!(!summary.has_opaque_policy_input, "{label}");
    }
}

#[test]
fn file_and_special_type_changes_yield_one_skipped_change() {
    let (_dir, root) = raw_repo();
    let file_blob = write_blob(&root, b"plain file\n");
    let link_blob = missing_blob(&root, b"targets/a");
    let base = commit_raw(
        &root,
        "file-to-link-base",
        &[RawEntry::new("100644", b"thing", &file_blob)],
        None,
    );
    let head = commit_raw(
        &root,
        "file-to-link-head",
        &[RawEntry::new("120000", b"thing", &link_blob)],
        Some(&base),
    );
    let summary = observe_summary(&root, &base, &head, ObserveBudget::standard()).unwrap();
    assert!(summary.rows.is_empty());
    summary.assert_partial_entries(1, 1);
    assert!(!summary.parent_has_special_entries);
    assert!(summary.head_has_special_entries);

    let base = commit_raw(
        &root,
        "link-to-file-base",
        &[RawEntry::new("120000", b"thing", &link_blob)],
        None,
    );
    let head = commit_raw(
        &root,
        "link-to-file-head",
        &[RawEntry::new("100644", b"thing", &file_blob)],
        Some(&base),
    );
    let summary = observe_summary(&root, &base, &head, ObserveBudget::standard()).unwrap();
    assert!(summary.rows.is_empty());
    summary.assert_partial_entries(1, 1);
    assert!(summary.parent_has_special_entries);
    assert!(!summary.head_has_special_entries);
}

#[test]
fn special_directory_transitions_enumerate_descendants() {
    let (_dir, root) = raw_repo();
    let file_a = write_blob(&root, b"a\n");
    let file_b = write_blob(&root, b"b\n");
    let docs_tree = raw_tree_entries(
        &root,
        &[
            RawEntry::new("100644", b"a.md", &file_a),
            RawEntry::new("100644", b"b.md", &file_b),
        ],
    );
    let link_oid = missing_blob(&root, b"docs-target");

    let base = commit_raw(
        &root,
        "dir-to-link-base",
        &[RawEntry::new("40000", b"docs", &docs_tree)],
        None,
    );
    let head = commit_raw(
        &root,
        "dir-to-link-head",
        &[RawEntry::new("120000", b"docs", &link_oid)],
        Some(&base),
    );
    let summary = observe_summary(&root, &base, &head, ObserveBudget::standard()).unwrap();
    summary.assert_partial_entries(3, 1);
    assert_eq!(summary.rows.len(), 2);
    assert_eq!(
        summary.rows["docs/a.md"],
        (ChangedFileKind::Deleted, (None, None, None))
    );
    assert_eq!(
        summary.rows["docs/b.md"],
        (ChangedFileKind::Deleted, (None, None, None))
    );
    assert!(!summary.rows.contains_key("docs"));
    assert!(summary.head_has_special_entries);
    assert!(!summary.parent_has_special_entries);

    let base = commit_raw(
        &root,
        "link-to-dir-base",
        &[RawEntry::new("120000", b"docs", &link_oid)],
        None,
    );
    let head = commit_raw(
        &root,
        "link-to-dir-head",
        &[RawEntry::new("40000", b"docs", &docs_tree)],
        Some(&base),
    );
    let summary = observe_summary(&root, &base, &head, ObserveBudget::standard()).unwrap();
    summary.assert_partial_entries(3, 1);
    assert_eq!(summary.rows.len(), 2);
    assert_eq!(
        summary.rows["docs/a.md"],
        (ChangedFileKind::Added, (None, None, None))
    );
    assert_eq!(
        summary.rows["docs/b.md"],
        (ChangedFileKind::Added, (None, None, None))
    );
    assert!(!summary.rows.contains_key("docs"));
    assert!(!summary.head_has_special_entries);
    assert!(summary.parent_has_special_entries);
}

#[test]
fn file_and_directory_transitions_list_both_paths_without_special_entries() {
    let (_dir, root) = raw_repo();
    let file = write_blob(&root, b"plain\n");
    let child = write_blob(&root, b"child\n");
    let plain = [RawEntry::new("100644", b"docs", &file)];
    let nested = [RawEntry::new("100644", b"docs/a.md", &child)];
    for (label, before, after, file_kind, child_kind) in [
        (
            "file-to-dir",
            &plain,
            &nested,
            ChangedFileKind::Deleted,
            ChangedFileKind::Added,
        ),
        (
            "dir-to-file",
            &nested,
            &plain,
            ChangedFileKind::Added,
            ChangedFileKind::Deleted,
        ),
    ] {
        let base = commit_raw(&root, label, before, None);
        let head = commit_raw(&root, label, after, Some(&base));
        let summary = observe_summary(&root, &base, &head, ObserveBudget::standard()).unwrap();
        assert_eq!(summary.rows.len(), 2, "{label}");
        assert_eq!(summary.rows["docs"], (file_kind, (None, None, None)));
        assert_eq!(summary.rows["docs/a.md"], (child_kind, (None, None, None)));
        assert_eq!(
            summary.completeness,
            ChangedFileCompleteness::Partial {
                projection_limited: false,
                paths_omitted: false,
                entries_omitted: false,
                rewrites_unresolved: true,
            }
        );
        assert_eq!((summary.total, summary.omitted), (None, None));
        assert!(!summary.parent_has_special_entries);
        assert!(!summary.head_has_special_entries);
    }
}

#[test]
fn link_blob_equal_to_deleted_file_is_not_paired_as_a_rename() {
    let (_dir, root) = raw_repo();
    let blob = write_blob(&root, b"shared bytes\n");
    let base = commit_raw(
        &root,
        "link-equal-base",
        &[RawEntry::new("100644", b"src/old.txt", &blob)],
        None,
    );
    let head = commit_raw(
        &root,
        "link-equal-head",
        &[RawEntry::new("120000", b"links/target", &blob)],
        Some(&base),
    );
    let summary = observe_summary(&root, &base, &head, ObserveBudget::standard()).unwrap();
    summary.assert_partial_entries(2, 1);
    assert_eq!(summary.rows.len(), 1);
    assert_eq!(
        summary.rows["src/old.txt"],
        (ChangedFileKind::Deleted, (None, None, None))
    );
    assert!(
        !summary
            .rows
            .values()
            .any(|(kind, _)| *kind == ChangedFileKind::Rewrite)
    );
    assert!(!summary.rows.contains_key("links/target"));

    let base = commit_raw(
        &root,
        "link-equal-reverse-base",
        &[RawEntry::new("120000", b"links/target", &blob)],
        None,
    );
    let head = commit_raw(
        &root,
        "link-equal-reverse-head",
        &[RawEntry::new("100644", b"src/new.txt", &blob)],
        Some(&base),
    );
    let summary = observe_summary(&root, &base, &head, ObserveBudget::standard()).unwrap();
    summary.assert_partial_entries(2, 1);
    assert_eq!(summary.rows.len(), 1);
    assert_eq!(
        summary.rows["src/new.txt"],
        (ChangedFileKind::Added, (None, None, None))
    );
    assert!(!summary.rows.contains_key("links/target"));
}

#[test]
fn special_entries_with_odd_names_are_counted_and_never_named() {
    let (_dir, root) = raw_repo();
    let old_blob = write_blob(&root, b"base\n");
    let new_blob = write_blob(&root, b"head\n");
    let link_oid = missing_blob(&root, b"targets/odd");
    let gitlink_oid = absent_commit(&root, "odd-gitlink");
    let base = commit_raw(
        &root,
        "odd-base",
        &[RawEntry::new("100644", b"tracked.txt", &old_blob)],
        None,
    );
    let head = commit_raw(
        &root,
        "odd-head",
        &[
            RawEntry::new("100644", b"tracked.txt", &new_blob),
            RawEntry::new("120000", b"link name with space", &link_oid),
            RawEntry::new("160000", "module-\u{e9}".as_bytes(), &gitlink_oid),
        ],
        Some(&base),
    );
    let summary = observe_summary(&root, &base, &head, ObserveBudget::standard()).unwrap();
    summary.assert_partial_entries(3, 2);
    assert_eq!(summary.rows.len(), 1);
    assert_eq!(
        summary.rows["tracked.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
    assert!(summary.head_has_special_entries);
    assert!(!summary.parent_has_special_entries);
    assert!(!summary.has_ambiguous_special_entries);
    assert!(!summary.has_opaque_policy_input);
    assert!(
        !summary
            .rows
            .keys()
            .any(|path| path.contains("link name with space") || path.contains("module-"))
    );
}

#[test]
fn opaque_policy_inputs_are_flagged_from_parent_and_head_walks() {
    let (_dir, root) = raw_repo();
    let old_blob = write_blob(&root, b"base\n");
    let new_blob = write_blob(&root, b"head\n");
    let special_oid = missing_blob(&root, b"targets/policy");

    let base = commit_raw(
        &root,
        "policy-base",
        &[
            RawEntry::new("100644", b"tracked.txt", &old_blob),
            RawEntry::new("120000", b".gitignore", &special_oid),
        ],
        None,
    );
    let head = commit_raw(
        &root,
        "policy-head",
        &[RawEntry::new("100644", b"tracked.txt", &new_blob)],
        Some(&base),
    );
    let summary = observe_summary(&root, &base, &head, ObserveBudget::standard()).unwrap();
    summary.assert_partial_entries(2, 1);
    assert!(summary.parent_has_special_entries);
    assert!(!summary.head_has_special_entries);
    assert!(summary.has_opaque_policy_input);

    let nested = raw_tree_entries(
        &root,
        &[RawEntry::new("120000", b".gitattributes", &special_oid)],
    );
    let base = commit_raw(
        &root,
        "nested-policy-base",
        &[RawEntry::new("100644", b"tracked.txt", &old_blob)],
        None,
    );
    let head = commit_raw(
        &root,
        "nested-policy-head",
        &[
            RawEntry::new("100644", b"tracked.txt", &new_blob),
            RawEntry::new("40000", b"config", &nested),
        ],
        Some(&base),
    );
    let summary = observe_summary(&root, &base, &head, ObserveBudget::standard()).unwrap();
    summary.assert_partial_entries(2, 1);
    assert!(!summary.parent_has_special_entries);
    assert!(summary.head_has_special_entries);
    assert!(summary.has_opaque_policy_input);
}

#[test]
fn prepared_git_from_files_marks_entry_omissions_partial_unsupported_tree_path() {
    let (_dir, root) = raw_repo();
    let old_blob = write_blob(&root, b"base\n");
    let new_blob = write_blob(&root, b"head\n");
    let link_oid = missing_blob(&root, b"targets/a");
    let base = commit_raw(
        &root,
        "prepared-base",
        &[RawEntry::new("100644", b"tracked.txt", &old_blob)],
        None,
    );
    let head = commit_raw(
        &root,
        "prepared-head",
        &[
            RawEntry::new("100644", b"tracked.txt", &new_blob),
            RawEntry::new("120000", b"links/current", &link_oid),
        ],
        Some(&base),
    );
    let interrupted = AtomicBool::new(false);
    let memory = MemoryBudget::new(16 * 1024 * 1024);
    let mut observation = Observation::open(
        &root,
        Instant::now() + Duration::from_secs(60),
        &interrupted,
        8 * 1024 * 1024,
        32 * 1024 * 1024,
        &memory,
    )
    .unwrap();
    let changed = observation
        .observe_changed_files_unmeasured(
            exact_oid(head.as_bytes()).unwrap(),
            exact_oid(base.as_bytes()).unwrap(),
            ChangedFileLimits {
                rows: 100,
                path_bytes: 100 * 1024,
            },
        )
        .unwrap();
    let prepared = PreparedGit::from_files(&changed).unwrap();
    let PreparedGit::Partial {
        files,
        total,
        omitted,
        reason_code,
    } = prepared
    else {
        panic!("entry omissions must produce a partial Git section");
    };
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "tracked.txt");
    assert_eq!(total, Some(2));
    assert_eq!(omitted, Some(1));
    assert!(matches!(
        reason_code,
        Some(GitPartialReason::UnsupportedTreePath)
    ));
}

#[test]
fn overlong_special_component_parent_only_and_child_only_abort_without_omission() {
    let (_dir, root) = raw_repo();
    let old_blob = write_blob(&root, b"base\n");
    let new_blob = write_blob(&root, b"head\n");
    let overlong_name = vec![b'a'; 256];
    let special_oid = absent_commit(&root, "overlong-component");
    let normal_base = commit_raw(
        &root,
        "overlong-normal-base",
        &[RawEntry::new("100644", b"tracked.txt", &old_blob)],
        None,
    );
    let normal_head_tree =
        raw_tree_entries(&root, &[RawEntry::new("100644", b"tracked.txt", &new_blob)]);
    for mode in ["120000", "160000"] {
        let bad_tree = raw_tree_entries(
            &root,
            &[
                RawEntry::new("100644", b"tracked.txt", &old_blob),
                RawEntry::new(mode, &overlong_name, &special_oid),
            ],
        );
        let bad_parent = commit_tree_oid(
            &root,
            &bad_tree,
            None,
            &format!("overlong-component-parent-{mode}"),
        );
        let child = commit_tree_oid(
            &root,
            &normal_head_tree,
            Some(&bad_parent),
            &format!("overlong-component-child-{mode}"),
        );
        assert_eq!(
            observe_summary(&root, &bad_parent, &child, ObserveBudget::standard()).err(),
            Some(ChangedFilesError::Withheld(
                ChangedFileInput::ParentTree,
                "unsupported-tree-path"
            )),
            "mode {mode}"
        );

        let bad_child_tree = raw_tree_entries(
            &root,
            &[
                RawEntry::new("100644", b"tracked.txt", &new_blob),
                RawEntry::new(mode, &overlong_name, &special_oid),
            ],
        );
        let bad_child = commit_tree_oid(
            &root,
            &bad_child_tree,
            Some(&normal_base),
            &format!("overlong-component-bad-child-{mode}"),
        );
        assert_eq!(
            observe_summary(&root, &normal_base, &bad_child, ObserveBudget::standard()).err(),
            Some(ChangedFilesError::Withheld(
                ChangedFileInput::HeadTree,
                "unsupported-tree-path"
            )),
            "mode {mode}"
        );
    }
}

#[test]
fn overlong_special_total_path_parent_only_and_child_only_abort_without_omission() {
    let (_dir, root) = raw_repo();
    let old_blob = write_blob(&root, b"base\n");
    let new_blob = write_blob(&root, b"head\n");
    let special_oid = absent_commit(&root, "overlong-total");
    let long_component = vec![b'd'; 250];
    let components = vec![long_component.as_slice(); 17];
    let normal_base = commit_raw(
        &root,
        "overlong-total-normal-base",
        &[RawEntry::new("100644", b"tracked.txt", &old_blob)],
        None,
    );
    let normal_head_tree =
        raw_tree_entries(&root, &[RawEntry::new("100644", b"tracked.txt", &new_blob)]);
    for mode in ["120000", "160000"] {
        let leaf = RawEntry::new(mode, b"x", &special_oid);
        let deep_tree = nested_directory_tree(&root, &components, &leaf);
        let bad_parent = commit_tree_oid(
            &root,
            &deep_tree,
            None,
            &format!("overlong-total-parent-{mode}"),
        );
        let child = commit_tree_oid(
            &root,
            &normal_head_tree,
            Some(&bad_parent),
            &format!("overlong-total-child-{mode}"),
        );
        assert_eq!(
            observe_summary(&root, &bad_parent, &child, ObserveBudget::standard()).err(),
            Some(ChangedFilesError::Budget("tree-path-cap")),
            "mode {mode}"
        );

        let bad_child = commit_tree_oid(
            &root,
            &deep_tree,
            Some(&normal_base),
            &format!("overlong-total-bad-child-{mode}"),
        );
        assert_eq!(
            observe_summary(&root, &normal_base, &bad_child, ObserveBudget::standard()).err(),
            Some(ChangedFilesError::Budget("tree-path-cap")),
            "mode {mode}"
        );
    }
}

#[test]
fn unsafe_special_paths_parent_only_and_child_only_abort_without_omission() {
    let (_dir, root) = raw_repo();
    let old_blob = write_blob(&root, b"base\n");
    let new_blob = write_blob(&root, b"head\n");
    let special_oid = absent_commit(&root, "unsafe-special");
    let normal_base = commit_raw(
        &root,
        "unsafe-normal-base",
        &[RawEntry::new("100644", b"tracked.txt", &old_blob)],
        None,
    );
    let normal_head_tree =
        raw_tree_entries(&root, &[RawEntry::new("100644", b"tracked.txt", &new_blob)]);
    let non_utf8 = [b'x', 0xff];
    let invalid: [&[u8]; 5] = [
        b"bad\\name".as_slice(),
        b".ledgerful".as_slice(),
        non_utf8.as_slice(),
        b"bad\x01name".as_slice(),
        b"line\nbreak".as_slice(),
    ];
    for (index, bad_name) in invalid.into_iter().enumerate() {
        for mode in ["120000", "160000"] {
            let bad_tree = raw_tree_entries(
                &root,
                &[
                    RawEntry::new("100644", b"tracked.txt", &old_blob),
                    RawEntry::new(mode, bad_name, &special_oid),
                ],
            );
            let bad_parent = commit_tree_oid(
                &root,
                &bad_tree,
                None,
                &format!("unsafe-parent-{index}-{mode}"),
            );
            let child = commit_tree_oid(
                &root,
                &normal_head_tree,
                Some(&bad_parent),
                &format!("unsafe-child-{index}-{mode}"),
            );
            assert_eq!(
                observe_summary(&root, &bad_parent, &child, ObserveBudget::standard()).err(),
                Some(ChangedFilesError::Withheld(
                    ChangedFileInput::ParentTree,
                    "unsupported-tree-path"
                )),
                "path {bad_name:?} mode {mode}"
            );

            let bad_child_tree = raw_tree_entries(
                &root,
                &[
                    RawEntry::new("100644", b"tracked.txt", &new_blob),
                    RawEntry::new(mode, bad_name, &special_oid),
                ],
            );
            let bad_child = commit_tree_oid(
                &root,
                &bad_child_tree,
                Some(&normal_base),
                &format!("unsafe-bad-child-{index}-{mode}"),
            );
            assert_eq!(
                observe_summary(&root, &normal_base, &bad_child, ObserveBudget::standard()).err(),
                Some(ChangedFilesError::Withheld(
                    ChangedFileInput::HeadTree,
                    "unsupported-tree-path"
                )),
                "path {bad_name:?} mode {mode}"
            );
        }
    }
}

#[test]
fn parent_only_or_child_only_missing_link_blob_is_never_read() {
    let (_dir, root) = raw_repo();
    let old_blob = write_blob(&root, b"base\n");
    let new_blob = write_blob(&root, b"head\n");
    let missing = missing_blob(&root, b"targets/absent");
    assert!(!git_object_exists(&root, &missing));
    assert!(!loose_object_path(&root, &missing).exists());
    let normal_base = commit_raw(
        &root,
        "missing-link-normal-base",
        &[RawEntry::new("100644", b"tracked.txt", &old_blob)],
        None,
    );

    let bad_parent = commit_raw(
        &root,
        "missing-link-parent",
        &[
            RawEntry::new("100644", b"tracked.txt", &old_blob),
            RawEntry::new("120000", b"links/missing", &missing),
        ],
        None,
    );
    let child = commit_raw(
        &root,
        "missing-link-child",
        &[RawEntry::new("100644", b"tracked.txt", &new_blob)],
        Some(&bad_parent),
    );
    let summary = observe_summary(&root, &bad_parent, &child, ObserveBudget::standard()).unwrap();
    summary.assert_partial_entries(2, 1);
    assert_eq!(
        summary.rows["tracked.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
    assert!(summary.parent_has_special_entries);
    assert!(!summary.head_has_special_entries);
    assert!(
        !summary
            .rows
            .keys()
            .any(|path| path.contains("links/missing"))
    );

    let bad_child = commit_raw(
        &root,
        "missing-link-bad-child",
        &[
            RawEntry::new("100644", b"tracked.txt", &new_blob),
            RawEntry::new("120000", b"links/missing", &missing),
        ],
        Some(&normal_base),
    );
    let summary =
        observe_summary(&root, &normal_base, &bad_child, ObserveBudget::standard()).unwrap();
    summary.assert_partial_entries(2, 1);
    assert_eq!(
        summary.rows["tracked.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
    assert!(!summary.parent_has_special_entries);
    assert!(summary.head_has_special_entries);
    assert!(
        !summary
            .rows
            .keys()
            .any(|path| path.contains("links/missing"))
    );
    assert!(object_read_result(&root, &missing, gix::objs::Kind::Blob).is_err());
}

#[test]
fn initialized_and_uninitialized_gitlink_foreign_oids_are_never_read_or_descended() {
    let (_dir, root) = raw_repo();
    let old_blob = write_blob(&root, b"base\n");
    let new_blob = write_blob(&root, b"head\n");
    let nested = root.join("sub");
    fs::create_dir_all(&nested).unwrap();
    init_repo(&nested);
    write_bytes(&nested, "canary.txt", b"canary-secret-0709");
    git(&nested, &["add", "--", "canary.txt"]);
    git(&nested, &["commit", "--quiet", "-m", "nested"]);
    let foreign = head_hex(&nested);
    assert!(nested.join(".git").exists());
    assert_eq!(
        fs::read(nested.join("canary.txt")).unwrap().as_slice(),
        b"canary-secret-0709"
    );
    assert!(!git_object_exists(&root, &foreign));
    fs::create_dir_all(root.join("empty_dir")).unwrap();
    let absent_dir = root.join("absent_dir");
    assert!(!absent_dir.exists());

    let normal_base = commit_raw(
        &root,
        "gitlink-normal-base",
        &[RawEntry::new("100644", b"tracked.txt", &old_blob)],
        None,
    );
    let cases: [(&str, &[u8]); 3] = [
        ("initialized", b"sub".as_slice()),
        ("uninitialized-empty", b"empty_dir".as_slice()),
        ("uninitialized-absent", b"absent_dir".as_slice()),
    ];
    for (label, path) in cases {
        let bad_parent = commit_raw(
            &root,
            &format!("{label}-parent"),
            &[
                RawEntry::new("100644", b"tracked.txt", &old_blob),
                RawEntry::new("160000", path, &foreign),
            ],
            None,
        );
        let child = commit_raw(
            &root,
            &format!("{label}-child"),
            &[RawEntry::new("100644", b"tracked.txt", &new_blob)],
            Some(&bad_parent),
        );
        let summary =
            observe_summary(&root, &bad_parent, &child, ObserveBudget::standard()).unwrap();
        summary.assert_partial_entries(2, 1);
        assert_eq!(
            summary.rows["tracked.txt"],
            (ChangedFileKind::Modified, (None, None, None))
        );
        assert!(summary.parent_has_special_entries, "{label}");
        assert!(!summary.head_has_special_entries, "{label}");
        assert_eq!(summary.rows.len(), 1, "{label}");

        let bad_child = commit_raw(
            &root,
            &format!("{label}-bad-child"),
            &[
                RawEntry::new("100644", b"tracked.txt", &new_blob),
                RawEntry::new("160000", path, &foreign),
            ],
            Some(&normal_base),
        );
        let summary =
            observe_summary(&root, &normal_base, &bad_child, ObserveBudget::standard()).unwrap();
        summary.assert_partial_entries(2, 1);
        assert_eq!(
            summary.rows["tracked.txt"],
            (ChangedFileKind::Modified, (None, None, None))
        );
        assert!(!summary.parent_has_special_entries, "{label}");
        assert!(summary.head_has_special_entries, "{label}");
        assert_eq!(summary.rows.len(), 1, "{label}");
    }
    assert!(!git_object_exists(&root, &foreign));
    assert!(object_read_result(&root, &foreign, gix::objs::Kind::Commit).is_err());
}

#[test]
fn submodule_pointer_change_never_reads_gitlink_object() {
    let (_dir, root) = raw_repo();
    let present_one = present_commit(&root, "present-one");
    let present_two = present_commit(&root, "present-two");
    let absent_one = absent_commit(&root, "absent-one");
    let absent_two = absent_commit(&root, "absent-two");
    assert!(git_object_exists(&root, &present_one));
    assert!(git_object_exists(&root, &present_two));
    assert!(!git_object_exists(&root, &absent_one));
    assert!(!git_object_exists(&root, &absent_two));
    for (label, from_oid, to_oid) in [
        ("present", &present_one, &present_two),
        ("absent", &absent_one, &absent_two),
    ] {
        let base = commit_raw(
            &root,
            &format!("{label}-pointer-base"),
            &[RawEntry::new("160000", b"sub", from_oid)],
            None,
        );
        let head = commit_raw(
            &root,
            &format!("{label}-pointer-head"),
            &[RawEntry::new("160000", b"sub", to_oid)],
            Some(&base),
        );
        let summary = observe_summary(&root, &base, &head, ObserveBudget::standard()).unwrap();
        assert!(summary.rows.is_empty(), "{label}");
        summary.assert_partial_entries(1, 1);
        assert!(summary.parent_has_special_entries, "{label}");
        assert!(summary.head_has_special_entries, "{label}");
    }
    assert!(object_read_result(&root, &present_one, gix::objs::Kind::Commit).is_ok());
    assert!(object_read_result(&root, &absent_one, gix::objs::Kind::Commit).is_err());
}

#[test]
fn line_counts_stay_aligned_with_rows_around_special_entries() {
    let (_dir, root) = raw_repo();
    let modified_old = write_blob(&root, b"one\ntwo\nthree\n");
    let modified_new = write_blob(&root, b"one\nTWO\nthree\nfour\n");
    let added_new = write_blob(&root, b"new1\nnew2\n");
    let unchanged = write_blob(&root, b"keep\n");
    let link_old = write_blob(&root, b"targets/old");
    let link_new = write_blob(&root, b"targets/new");
    let gitold = present_commit(&root, "line-old");
    let gitnew = present_commit(&root, "line-new");
    let base = commit_raw(
        &root,
        "line-base",
        &[
            RawEntry::new("100644", b"text/modified.txt", &modified_old),
            RawEntry::new("100644", b"text/unchanged.txt", &unchanged),
            RawEntry::new("120000", b"links/current", &link_old),
            RawEntry::new("160000", b"modules/sub", &gitold),
        ],
        None,
    );
    let head = commit_raw(
        &root,
        "line-head",
        &[
            RawEntry::new("100644", b"text/modified.txt", &modified_new),
            RawEntry::new("100644", b"text/added.txt", &added_new),
            RawEntry::new("100644", b"text/unchanged.txt", &unchanged),
            RawEntry::new("120000", b"links/current", &link_new),
            RawEntry::new("160000", b"modules/added", &gitnew),
        ],
        Some(&base),
    );
    let expected: BTreeMap<String, Counts> = numstat_oracle(&root, &base, &head, "--no-renames")
        .into_iter()
        .filter(|(path, _)| matches!(path.as_str(), "text/modified.txt" | "text/added.txt"))
        .collect();
    let _hook = OptionalStatsHook::pinned();
    let summary = observe_summary(&root, &base, &head, ObserveBudget::metered()).unwrap();
    summary.assert_partial_entries(5, 3);
    assert_eq!(counts_only(summary.rows.clone()), expected);
    let modified = summary.rows["text/modified.txt"];
    let added = summary.rows["text/added.txt"];
    assert_eq!(modified.0, ChangedFileKind::Modified);
    assert_eq!(added.0, ChangedFileKind::Added);
    assert_eq!(summary.rows.len(), 2);
}

#[test]
fn special_entries_spend_entry_depth_and_work_budgets() {
    let (_dir, root) = raw_repo();
    let old_blob = write_blob(&root, b"base\n");
    let new_blob = write_blob(&root, b"head\n");
    let missing = missing_blob(&root, b"targets/budget");
    let normal_base = commit_raw(
        &root,
        "budget-normal-base",
        &[RawEntry::new("100644", b"tracked.txt", &old_blob)],
        None,
    );

    let leaf = RawEntry::new("120000", b"p", &missing);
    let mut chain = raw_tree_entries(&root, std::slice::from_ref(&leaf));
    for _ in 0..31 {
        let directory = RawEntry::new("40000", b"d", &chain);
        chain = raw_tree_entries(&root, std::slice::from_ref(&directory));
    }
    let deep_tree = raw_tree_entries(
        &root,
        &[
            RawEntry::new("100644", b"tracked.txt", &new_blob),
            RawEntry::new("40000", b"d", &chain),
        ],
    );
    let deep_head = commit_tree_oid(&root, &deep_tree, Some(&normal_base), "deep-head");
    assert_eq!(
        observe_summary(&root, &normal_base, &deep_head, ObserveBudget::standard()).err(),
        Some(ChangedFilesError::Budget("tree-depth-cap"))
    );

    let special_entries: Vec<RawEntry> = (0..4096)
        .map(|index| {
            let name = format!("z{index:04}");
            RawEntry::new("120000", name.as_bytes(), &missing)
        })
        .collect();
    let specials_tree = raw_tree_entries(&root, &special_entries);
    let entry_cap_tree = raw_tree_entries(
        &root,
        &[
            RawEntry::new("100644", b"tracked.txt", &new_blob),
            RawEntry::new("40000", b"specials", &specials_tree),
        ],
    );
    let entry_cap_head =
        commit_tree_oid(&root, &entry_cap_tree, Some(&normal_base), "entry-cap-head");
    assert_eq!(
        observe_summary(
            &root,
            &normal_base,
            &entry_cap_head,
            ObserveBudget::standard()
        )
        .err(),
        Some(ChangedFilesError::Budget("tree-walk-entry-cap"))
    );

    let work_head = commit_raw(
        &root,
        "work-head",
        &[
            RawEntry::new("100644", b"tracked.txt", &new_blob),
            RawEntry::new("120000", b"links/current", &missing),
        ],
        Some(&normal_base),
    );
    let tight = ObserveBudget {
        work_units: 1,
        ..ObserveBudget::standard()
    };
    assert_eq!(
        observe_summary(&root, &normal_base, &work_head, tight).err(),
        Some(ChangedFilesError::Budget("work-cap"))
    );
}

#[test]
fn special_case_alias_collisions_are_refused_by_strict_walk_and_flagged_by_diff() {
    let (_dir, root) = raw_repo();
    let old_blob = write_blob(&root, b"base\n");
    let new_blob = write_blob(&root, b"head\n");
    let link_one = missing_blob(&root, b"targets/upper");
    let link_two = missing_blob(&root, b"targets/lower");
    let normal_base = commit_raw(
        &root,
        "alias-normal-base",
        &[RawEntry::new("100644", b"tracked.txt", &old_blob)],
        None,
    );
    let bad_head = commit_raw(
        &root,
        "alias-head",
        &[
            RawEntry::new("100644", b"tracked.txt", &new_blob),
            RawEntry::new("120000", b"Docs", &link_one),
            RawEntry::new("120000", b"docs", &link_two),
        ],
        Some(&normal_base),
    );
    let summary =
        observe_summary(&root, &normal_base, &bad_head, ObserveBudget::standard()).unwrap();
    summary.assert_partial_entries(3, 2);
    assert_eq!(summary.rows.len(), 1);
    assert_eq!(
        summary.rows["tracked.txt"],
        (ChangedFileKind::Modified, (None, None, None))
    );
    assert!(!summary.parent_has_special_entries);
    assert!(summary.head_has_special_entries);
    assert!(summary.has_ambiguous_special_entries);
    assert!(!summary.head_has_unsupported_checkout_path);
    assert_eq!(
        strict_walk_error(&root, &bad_head, &normal_base, true),
        Some("tree-path-alias")
    );

    let bad_parent = commit_raw(
        &root,
        "alias-parent",
        &[
            RawEntry::new("100644", b"tracked.txt", &old_blob),
            RawEntry::new("120000", b"Docs", &link_one),
            RawEntry::new("120000", b"docs", &link_two),
        ],
        None,
    );
    let normal_head = commit_raw(
        &root,
        "alias-normal-head",
        &[RawEntry::new("100644", b"tracked.txt", &new_blob)],
        Some(&bad_parent),
    );
    let summary =
        observe_summary(&root, &bad_parent, &normal_head, ObserveBudget::standard()).unwrap();
    summary.assert_partial_entries(3, 2);
    assert_eq!(summary.rows.len(), 1);
    assert!(summary.parent_has_special_entries);
    assert!(!summary.head_has_special_entries);
    assert!(summary.has_ambiguous_special_entries);
    assert_eq!(
        strict_walk_error(&root, &normal_head, &bad_parent, false),
        Some("tree-path-alias")
    );
}
