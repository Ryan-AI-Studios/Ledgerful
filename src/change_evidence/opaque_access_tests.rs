//! Positive controls for the test-only access probe at shared boundaries.

use super::access_probe::{self, FsOp, ViolationKind};
use super::baseline_discovery::OpaqueDiscovery;
use super::buffer::MemoryBudget;
use super::contained::{ContainedRoot, ReadBudget, ReadError};
use super::git::{self, exact_oid};
use super::inventory::{InventoryError, InventoryLimits};
use super::opaque::{AttestationEvidence, OpaqueEntries, OpaqueKind};
use super::pack::Work;
use super::pack_store::Observation;
use super::pack_store::changed_files::{
    ChangedFileCompleteness, ChangedFileKind, ChangedFileLimits,
};
use super::pack_store::paired_checkout::{
    CheckoutLimits, FirstDefaultIndexedHeadPass, HeadCheckoutRequest,
};
use super::tracked_attributes::TrackedAttributeError;
use crate::commands::baseline::extract::capture_snapshot::{
    CaptureSnapshot, CaptureSnapshotLimits, extract_capture_snapshot,
};
use crate::index::orchestrator::PARSER_VERSION;
use crate::state::layout::{Layout, StateDirOrigin};
use gix::ObjectId;
use gix::objs::Kind;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

fn fixture_root(fixture: &tempfile::TempDir) -> PathBuf {
    #[cfg(windows)]
    let path = dunce::canonicalize(fixture.path()).expect("canonicalize private fixture");
    #[cfg(target_os = "linux")]
    let path = fixture.path().to_path_buf();
    path
}

#[test]
fn access_probe_positive_controls_fail_on_prohibited_fs_and_object_calls() {
    let fixture = tempfile::tempdir().unwrap();
    let root_path = fixture_root(&fixture);
    std::fs::create_dir(root_path.join("links")).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let canary = outside.path().join("outside-canary");
    std::fs::write(&canary, b"probe-canary").unwrap();
    let link_path = root_path.join("links/current");
    #[cfg(target_os = "linux")]
    std::os::unix::fs::symlink(&canary, &link_path).unwrap();
    #[cfg(windows)]
    std::fs::write(&link_path, b"surrogate-canary").unwrap();
    let gitlink = root_path.join("modules/sub");
    std::fs::create_dir_all(&gitlink).unwrap();
    std::fs::write(gitlink.join("child.txt"), b"gitlink-child").unwrap();

    let interrupted = AtomicBool::new(false);
    let deadline = Instant::now() + Duration::from_secs(10);
    let memory = MemoryBudget::new(64 * 1024);
    let budget = ReadBudget::new(16 * 1024, deadline, &interrupted);
    let mut root = ContainedRoot::open(&root_path, &budget).unwrap();
    let link_oid = exact_oid(b"1111111111111111111111111111111111111111").unwrap();
    let gitlink_oid = exact_oid(b"2222222222222222222222222222222222222222").unwrap();

    let probe = access_probe::arm();
    access_probe::forbid_fs(FsOp::Read, "links/current");
    let mut read_budget = ReadBudget::new(16 * 1024, deadline, &interrupted);
    let result = root.read_reserved_file("links/current", 16, &mut read_budget, &memory, 16);
    assert!(matches!(result, Err(ReadError::SeamProhibited)));
    let violations = access_probe::violations();
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].kind, ViolationKind::Fs(FsOp::Read));
    assert_eq!(violations[0].path.as_deref(), Some("links/current"));
    assert_eq!(access_probe::denied_fs_count(FsOp::Read), 1);
    assert_eq!(access_probe::allowed_fs_count(FsOp::Read), 0);
    drop(probe);

    let probe = access_probe::arm();
    access_probe::forbid_fs(FsOp::ObserveEntry, "links/current");
    let result = root.observe_entry("links/current", false, &budget);
    assert!(matches!(result, Err(ReadError::SeamProhibited)));
    let violations = access_probe::violations();
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].kind, ViolationKind::Fs(FsOp::ObserveEntry));
    assert_eq!(violations[0].path.as_deref(), Some("links/current"));
    assert_eq!(access_probe::denied_fs_count(FsOp::ObserveEntry), 1);
    drop(probe);

    let probe = access_probe::arm();
    access_probe::forbid_fs(FsOp::List, "modules/sub");
    let result = root.list("modules/sub", 16, &budget);
    assert!(matches!(result, Err(ReadError::SeamProhibited)));
    let violations = access_probe::violations();
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].kind, ViolationKind::Fs(FsOp::List));
    assert_eq!(violations[0].path.as_deref(), Some("modules/sub"));
    assert_eq!(access_probe::denied_fs_count(FsOp::List), 1);
    drop(probe);

    let probe = access_probe::arm();
    access_probe::forbid_fs(FsOp::Read, "modules/sub/");
    let mut budget = ReadBudget::new(16 * 1024, deadline, &interrupted);
    let result = root.read("modules/sub/child.txt", 16, &mut budget);
    assert!(matches!(result, Err(ReadError::SeamProhibited)));
    let violations = access_probe::violations();
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].kind, ViolationKind::Fs(FsOp::Read));
    assert_eq!(violations[0].path.as_deref(), Some("modules/sub/child.txt"));
    assert_eq!(access_probe::denied_fs_count(FsOp::Read), 1);
    drop(probe);

    let probe = access_probe::arm();
    access_probe::forbid_object(link_oid);
    let mut observation = Observation::open(
        &root_path,
        deadline,
        &interrupted,
        16 * 1024,
        16 * 1024,
        &memory,
    )
    .unwrap();
    let result = observation.object(link_oid, Kind::Blob, 4096);
    assert!(matches!(result, Err("seam-prohibited-object-access")));
    let violations = access_probe::violations();
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].kind, ViolationKind::Object);
    assert_eq!(violations[0].object, Some(link_oid));
    assert_eq!(access_probe::denied_object_count(), 1);
    assert_eq!(access_probe::allowed_object_count(), 0);
    drop(observation);
    drop(probe);

    let probe = access_probe::arm();
    access_probe::forbid_object(gitlink_oid);
    let mut work = Work::new(deadline, &interrupted, 16 * 1024, &memory);
    let mut io_budget = ReadBudget::new(16 * 1024, deadline, &interrupted);
    let result = git::read_loose(
        &root,
        gitlink_oid,
        Kind::Commit,
        4096,
        &mut work,
        &mut io_budget,
    );
    assert!(matches!(result, Err("seam-prohibited-object-access")));
    let violations = access_probe::violations();
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].kind, ViolationKind::Object);
    assert_eq!(violations[0].object, Some(gitlink_oid));
    assert_eq!(access_probe::denied_object_count(), 1);
    assert_eq!(access_probe::allowed_object_count(), 0);
    drop(probe);
}

fn physical_root(dir: &tempfile::TempDir) -> PathBuf {
    #[cfg(windows)]
    let path = dunce::canonicalize(dir.path()).expect("canonicalize private fixture");
    #[cfg(target_os = "linux")]
    let path = std::fs::canonicalize(dir.path()).expect("canonicalize private fixture");
    path
}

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

fn git_output(root: &Path, args: &[&str]) -> std::process::Output {
    git_command(root, args).output().expect("run fixture git")
}

fn git_text(root: &Path, args: &[&str]) -> String {
    let output = git_output(root, args);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("utf8 fixture git stdout")
        .trim()
        .to_owned()
}

fn git_stdin(root: &Path, args: &[&str], input: &[u8]) -> String {
    let mut child = git_command(root, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn fixture git");
    {
        let mut stdin = child.stdin.take().expect("fixture git stdin");
        stdin.write_all(input).expect("write fixture git stdin");
    }
    let output = child.wait_with_output().expect("wait fixture git");
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("utf8 fixture git stdout")
        .trim()
        .to_owned()
}

fn init_repo(root: &Path) {
    git_text(
        root,
        &["init", "--quiet", "--object-format=sha1", "--template="],
    );
    git_text(root, &["config", "core.autocrlf", "false"]);
    git_text(root, &["config", "core.filemode", "false"]);
    #[cfg(windows)]
    git_text(root, &["config", "core.symlinks", "false"]);
    std::fs::create_dir_all(root.join(".git/objects/pack")).expect("create fixture pack directory");
    std::fs::create_dir_all(root.join(".ledgerful/state")).expect("create fixture state directory");
    std::fs::write(root.join(".ledgerful/config.toml"), b"").expect("write fixture config");
}

fn store_blob(root: &Path, content: &[u8]) -> String {
    git_stdin(root, &["hash-object", "-w", "--stdin"], content)
}

fn absent_blob(root: &Path, content: &[u8]) -> String {
    git_stdin(root, &["hash-object", "--stdin"], content)
}

fn assert_object_absent(root: &Path, oid: &str) {
    let output = git_output(root, &["cat-file", "-e", oid]);
    assert!(
        !output.status.success(),
        "fixture object {oid} unexpectedly exists"
    );
    let loose = root.join(".git/objects").join(&oid[..2]).join(&oid[2..]);
    assert!(
        !loose.exists(),
        "fixture loose object {oid} unexpectedly exists"
    );
}

fn write_raw_tree(root: &Path, entries: &[(&str, &[u8], &str)]) -> String {
    let mut bytes = Vec::new();
    for (mode, name, oid) in entries {
        bytes.extend_from_slice(mode.as_bytes());
        bytes.push(b' ');
        bytes.extend_from_slice(name);
        bytes.push(0);
        let id = ObjectId::from_hex(oid.as_bytes()).expect("fixture tree oid");
        bytes.extend_from_slice(id.as_bytes());
    }
    git_stdin(
        root,
        &["hash-object", "--literally", "-t", "tree", "-w", "--stdin"],
        &bytes,
    )
}

fn store_commit(root: &Path, tree: &str, parent: Option<&str>, message: &str) -> String {
    let mut body = format!("tree {tree}\n");
    if let Some(parent) = parent {
        body.push_str(&format!("parent {parent}\n"));
    }
    body.push_str(
        "author Fixture Operator <fixture@example.invalid> 1700000000 +0000\n\
         committer Fixture Operator <fixture@example.invalid> 1700000000 +0000\n\n",
    );
    body.push_str(message);
    body.push('\n');
    git_stdin(
        root,
        &["hash-object", "-t", "commit", "-w", "--stdin"],
        body.as_bytes(),
    )
}

fn point_head(root: &Path, commit: &str) {
    let branch = git_text(root, &["symbolic-ref", "--short", "HEAD"]);
    let target = format!("refs/heads/{branch}");
    git_text(root, &["update-ref", target.as_str(), commit]);
}

fn stage_entry(root: &Path, mode: &str, oid: &str, path: &str) {
    let spec = format!("{mode},{oid},{path}");
    git_text(
        root,
        &["update-index", "--add", "--cacheinfo", spec.as_str()],
    );
}

fn layout_for(root: &Path) -> Layout {
    Layout::new(camino::Utf8Path::from_path(root).expect("utf8 fixture root"))
}

fn empty_snapshot(head: &str) -> CaptureSnapshot {
    let mut conn = rusqlite::Connection::open_in_memory().expect("open fixture snapshot db");
    conn.execute_batch(
        "CREATE TABLE project_files (
            id INTEGER PRIMARY KEY, parse_status TEXT, file_path TEXT,
            content_hash TEXT, parser_version TEXT, file_size INTEGER, mtime_ns INTEGER
         );
         CREATE TABLE structural_edges (
             caller_file_id INTEGER, callee_file_id INTEGER,
             resolution_status TEXT, evidence TEXT
         );
         CREATE TABLE index_metadata (key TEXT, value TEXT);",
    )
    .expect("create fixture snapshot schema");
    conn.execute(
        "INSERT INTO index_metadata(key,value) VALUES ('head_hash',?1)",
        rusqlite::params![head],
    )
    .expect("seed head hash");
    conn.execute(
        "INSERT INTO index_metadata(key,value) VALUES ('last_indexed_at','2026-01-01T00:00:00Z')",
        [],
    )
    .expect("seed index time");
    conn.execute(
        "INSERT INTO index_metadata(key,value) VALUES ('parser_version',?1)",
        rusqlite::params![PARSER_VERSION],
    )
    .expect("seed parser version");
    let tx = conn.transaction().expect("fixture snapshot transaction");
    let snapshot = extract_capture_snapshot(
        &tx,
        CaptureSnapshotLimits {
            active_files: 16,
            scanned_files: 16,
            scanned_edges: 16,
            scanned_metadata: 16,
            text_bytes: 64 * 1024,
        },
    )
    .expect("extract fixture snapshot");
    drop(tx);
    snapshot
}

fn forbid_opaque(path: &str) {
    for op in [FsOp::Read, FsOp::List, FsOp::ObserveEntry] {
        access_probe::forbid_fs(op, path);
        let subtree = format!("{path}/");
        access_probe::forbid_fs(op, &subtree);
    }
}

fn forbid_target(path: &str) {
    for op in [
        FsOp::Read,
        FsOp::List,
        FsOp::ObserveEntry,
        FsOp::ObserveOpaque,
    ] {
        access_probe::forbid_fs(op, path);
    }
}

fn touched_fs_path(path: &str) -> bool {
    access_probe::fs_calls().iter().any(|call| {
        call.path == path
            || call
                .path
                .strip_prefix(path)
                .is_some_and(|tail| tail.starts_with('/'))
    })
}

fn assert_opaque_fs_calls(opaque_paths: &[&str]) {
    for call in access_probe::fs_calls() {
        for raw_path in opaque_paths {
            let path = *raw_path;
            let under = call.path == path
                || call
                    .path
                    .strip_prefix(path)
                    .is_some_and(|tail| tail.starts_with('/'));
            if under {
                assert_eq!(call.path, path, "descended into opaque path {}", call.path);
                assert_eq!(
                    call.op,
                    FsOp::ObserveOpaque,
                    "unexpected {:?} on opaque path {}",
                    call.op,
                    call.path
                );
                assert!(call.allowed, "denied opaque observation at {}", call.path);
            }
        }
        assert!(
            !call.path.contains("canary"),
            "touched canary path {}",
            call.path
        );
    }
}

fn assert_only_observe_opaque_calls(path: &str) {
    let mut observed = 0;
    for call in access_probe::fs_calls() {
        if call.path == path
            || call
                .path
                .strip_prefix(path)
                .is_some_and(|tail| tail.starts_with('/'))
        {
            assert_eq!(
                call.path, path,
                "descended into opaque policy path {}",
                call.path
            );
            assert_eq!(
                call.op,
                FsOp::ObserveOpaque,
                "unexpected {:?} on opaque policy path {}",
                call.op,
                call.path
            );
            assert!(call.allowed);
            observed += 1;
        }
    }
    assert!(
        observed >= 1,
        "expected an opaque observation of policy path {path}"
    );
}

struct SpecialFixture {
    root: PathBuf,
    link_blob: ObjectId,
    gitlink_sub: ObjectId,
    gitlink_empty: ObjectId,
    parent: ObjectId,
    head: ObjectId,
    head_tree: ObjectId,
}

fn build_special_fixture(outer: &tempfile::TempDir) -> SpecialFixture {
    let outer_root = physical_root(outer);
    let root = outer_root.join("repo");
    std::fs::create_dir_all(root.join("links")).expect("create fixture links directory");
    std::fs::create_dir_all(root.join("modules/sub/.git"))
        .expect("create fixture initialized gitlink");
    std::fs::create_dir_all(root.join("modules/empty")).expect("create fixture empty gitlink");
    std::fs::write(outer_root.join("canary.txt"), b"OUTSIDE-SECRET-CANARY-0709")
        .expect("write fixture canary");
    init_repo(&root);
    std::fs::write(
        root.join("modules/sub/canary.txt"),
        b"SUBMODULE-CANARY-0709",
    )
    .expect("write fixture submodule canary");
    #[cfg(target_os = "linux")]
    std::os::unix::fs::symlink("../../canary.txt", root.join("links/current"))
        .expect("create linux fixture symlink");
    #[cfg(windows)]
    std::fs::write(root.join("links/current"), b"../../canary.txt")
        .expect("write windows fixture surrogate");
    let link_blob_text = store_blob(&root, b"../../canary.txt");
    let link_blob = exact_oid(link_blob_text.as_bytes()).expect("fixture link blob oid");
    let gitlink_sub_text = "2222222222222222222222222222222222222222".to_owned();
    let gitlink_empty_text = "3333333333333333333333333333333333333333".to_owned();
    assert_object_absent(&root, &gitlink_sub_text);
    assert_object_absent(&root, &gitlink_empty_text);
    let gitlink_sub = exact_oid(gitlink_sub_text.as_bytes()).expect("fixture gitlink oid");
    let gitlink_empty = exact_oid(gitlink_empty_text.as_bytes()).expect("fixture gitlink oid");
    let parent_blob = store_blob(&root, b"ordinary parent\n");
    let head_blob = store_blob(&root, b"ordinary head\n");
    std::fs::write(root.join("tracked.txt"), b"ordinary head\n")
        .expect("write fixture tracked file");
    stage_entry(&root, "120000", &link_blob_text, "links/current");
    stage_entry(&root, "160000", &gitlink_sub_text, "modules/sub");
    stage_entry(&root, "160000", &gitlink_empty_text, "modules/empty");
    stage_entry(&root, "100644", &head_blob, "tracked.txt");
    let head_tree_text = git_text(&root, &["write-tree"]);
    let head_tree = exact_oid(head_tree_text.as_bytes()).expect("fixture head tree oid");
    stage_entry(&root, "100644", &parent_blob, "tracked.txt");
    let parent_tree_text = git_text(&root, &["write-tree"]);
    stage_entry(&root, "100644", &head_blob, "tracked.txt");
    assert_eq!(
        git_text(&root, &["write-tree"]),
        head_tree_text,
        "fixture index must match head tree"
    );
    let parent_text = store_commit(&root, &parent_tree_text, None, "special fixture parent");
    let head_text = store_commit(
        &root,
        &head_tree_text,
        Some(&parent_text),
        "special fixture head",
    );
    point_head(&root, &head_text);
    let parent = exact_oid(parent_text.as_bytes()).expect("fixture parent commit oid");
    let head = exact_oid(head_text.as_bytes()).expect("fixture head commit oid");
    SpecialFixture {
        root,
        link_blob,
        gitlink_sub,
        gitlink_empty,
        parent,
        head,
        head_tree,
    }
}

#[test]
fn strict_walk_baseline_proof_and_attestation_never_access_opaque_targets_or_objects() {
    let outer = tempfile::tempdir().expect("create fixture tempdir");
    let fixture = build_special_fixture(&outer);
    let layout = layout_for(&fixture.root);
    let snapshot = empty_snapshot(&fixture.head.to_string());
    let limits = InventoryLimits {
        entries: 4_096,
        directories: 4_096,
    };
    let checkout_limits = CheckoutLimits {
        inventory: limits,
        read_bytes: 4 * 1024 * 1024,
        work_units: 64 * 1024 * 1024,
    };
    let interrupted = AtomicBool::new(false);
    let deadline = Instant::now() + Duration::from_secs(60);

    let probe = access_probe::arm();
    for path in ["links/current", "modules/sub", "modules/empty"] {
        forbid_opaque(path);
    }
    access_probe::forbid_fs(FsOp::ObserveOpaque, "modules/sub/canary.txt");
    access_probe::forbid_fs(FsOp::ObserveOpaque, "modules/sub/.git");
    forbid_target("../../canary.txt");
    forbid_target("../canary.txt");
    access_probe::forbid_object(fixture.link_blob);
    access_probe::forbid_object(fixture.gitlink_sub);
    access_probe::forbid_object(fixture.gitlink_empty);

    let memory = MemoryBudget::new(4 * 1024 * 1024);
    let mut observation = Observation::open_scoped(
        &layout,
        StateDirOrigin::RepositoryLocal,
        deadline,
        &interrupted,
        4 * 1024 * 1024,
        64 * 1024 * 1024,
        &memory,
    )
    .expect("open scoped fixture observation");

    let walk = observation
        .match_staged_tree(fixture.head_tree)
        .expect("strict staged tree match");
    assert_eq!(walk.files(), 1);
    assert_eq!(walk.opaque_count(), 3);
    assert_eq!(walk.directory_count(), 2);
    let mut opaque_names: Vec<(Vec<u8>, OpaqueKind)> = walk
        .opaque_entries()
        .map(|(path, kind, _)| (path.to_vec(), kind))
        .collect();
    opaque_names.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(
        opaque_names,
        vec![
            (b"links/current".to_vec(), OpaqueKind::Link),
            (b"modules/empty".to_vec(), OpaqueKind::Gitlink),
            (b"modules/sub".to_vec(), OpaqueKind::Gitlink),
        ]
    );
    drop(walk);

    let matched = observation
        .match_index_inputs(fixture.head, fixture.head_tree, &snapshot)
        .expect("matched index inputs");
    assert_eq!(matched.rows, 0);
    assert_eq!(matched.opaque.len(), 3);
    assert_eq!(
        matched.opaque.exact_kind(b"links/current"),
        Some(OpaqueKind::Link)
    );
    assert_eq!(
        matched.opaque.exact_kind(b"modules/sub"),
        Some(OpaqueKind::Gitlink)
    );
    assert_eq!(
        matched.opaque.exact_kind(b"modules/empty"),
        Some(OpaqueKind::Gitlink)
    );

    let symlinks = observation
        .observe_local_git_config()
        .expect("local git config")
        .symlinks;
    #[cfg(windows)]
    assert_eq!(symlinks, Some(false));
    #[cfg(target_os = "linux")]
    assert!(symlinks.is_none_or(|value| value));

    let opaque = OpaqueDiscovery {
        entries: &matched.opaque,
        symlinks,
    };
    let discovery = observation
        .test_observe_discovery(&snapshot, &layout, Some(&opaque))
        .expect("opaque-aware baseline discovery");
    assert_eq!(discovery.membership.require_exact(), Ok(0));

    let inventory = observation
        .observe_worktree_inventory_witness(fixture.head_tree, limits)
        .expect("inventory witness");
    assert_eq!(inventory.counts.entries_observed, 8);
    assert_eq!(inventory.counts.directories_visited, 3);
    assert_eq!(inventory.counts.directories_pruned, 0);
    assert_eq!(inventory.counts.untracked_files, 0);

    let attributes = observation
        .observe_tracked_attribute_witness(fixture.head_tree)
        .expect("tracked attribute witness");
    assert_eq!(attributes.files_verified, 1);

    let changes = observation
        .observe_changed_files(
            fixture.head,
            fixture.parent,
            ChangedFileLimits {
                rows: 100,
                path_bytes: 100 * 1024,
            },
        )
        .expect("changed files");
    assert_eq!(changes.files().len(), 1);
    assert_eq!(changes.files()[0].kind, ChangedFileKind::Modified);
    assert_eq!(changes.files()[0].path(), "tracked.txt");
    assert_eq!(changes.total, Some(1));
    assert_eq!(changes.omitted, Some(0));
    assert_eq!(changes.completeness, ChangedFileCompleteness::Complete);

    let expected_evidence = matched.opaque.evidence(fixture.head, fixture.head_tree);
    let evidence = observation
        .attestation_evidence_for_tree(fixture.head, fixture.head_tree)
        .expect("tree evidence");
    assert_eq!(evidence, expected_evidence);
    assert!(matches!(
        evidence,
        AttestationEvidence::Opaque { base, tree, count: 3, .. }
            if base == fixture.head && tree == fixture.head_tree
    ));

    assert!(
        access_probe::violations().is_empty(),
        "unexpected probe violations: {:?}",
        access_probe::violations()
    );
    for op in [
        FsOp::Read,
        FsOp::List,
        FsOp::ObserveEntry,
        FsOp::ObserveOpaque,
    ] {
        assert_eq!(access_probe::denied_fs_count(op), 0, "{op:?}");
    }
    assert_eq!(access_probe::denied_object_count(), 0);
    assert!(access_probe::allowed_fs_count(FsOp::ObserveOpaque) >= 3);
    assert_opaque_fs_calls(&["links/current", "modules/sub", "modules/empty"]);
    for call in access_probe::object_calls() {
        assert!(
            ![
                fixture.link_blob,
                fixture.gitlink_sub,
                fixture.gitlink_empty
            ]
            .contains(&call.id)
        );
    }
    drop(observation);

    let proof_memory = MemoryBudget::new(4 * 1024 * 1024);
    let proof = FirstDefaultIndexedHeadPass::begin(
        HeadCheckoutRequest {
            layout: &layout,
            origin: StateDirOrigin::RepositoryLocal,
            head: fixture.head,
        },
        &snapshot,
        checkout_limits,
        deadline,
        &interrupted,
        &proof_memory,
    )
    .and_then(FirstDefaultIndexedHeadPass::compare_next)
    .expect("default indexed head proof");
    assert_eq!(proof.head(), fixture.head);
    assert_eq!(proof.tree(), fixture.head_tree);
    assert_eq!(proof.attestation_evidence(), expected_evidence);
    assert!(
        access_probe::violations().is_empty(),
        "unexpected proof probe violations: {:?}",
        access_probe::violations()
    );
    assert_eq!(access_probe::denied_object_count(), 0);
    assert_opaque_fs_calls(&["links/current", "modules/sub", "modules/empty"]);
    drop(proof);
    drop(probe);

    missing_link_blob_case(true);
    missing_link_blob_case(false);
    absent_gitlink_case();
}

fn missing_link_blob_case(parent_only: bool) {
    let outer = tempfile::tempdir().expect("create missing-link fixture tempdir");
    let outer_root = physical_root(&outer);
    let root = outer_root.join("repo");
    std::fs::create_dir_all(root.join("links")).expect("create missing-link directory");
    init_repo(&root);
    std::fs::write(
        outer_root.join("missing-canary.txt"),
        b"MISSING-LINK-CANARY-0709",
    )
    .expect("write missing-link canary");
    #[cfg(target_os = "linux")]
    std::os::unix::fs::symlink("../../missing-canary.txt", root.join("links/current"))
        .expect("create linux missing-link symlink");
    #[cfg(windows)]
    std::fs::write(root.join("links/current"), b"../../missing-canary.txt")
        .expect("write windows missing-link surrogate");
    let missing_oid = absent_blob(&root, b"missing-link-target-0709");
    assert_object_absent(&root, &missing_oid);
    let link_tree = write_raw_tree(
        &root,
        &[("120000", b"current".as_slice(), missing_oid.as_str())],
    );
    let old_blob = store_blob(&root, b"ordinary old\n");
    let new_blob = store_blob(&root, b"ordinary new\n");
    std::fs::write(root.join("tracked.txt"), b"ordinary new\n")
        .expect("write missing-link tracked file");
    let (parent_tree, head_tree) = if parent_only {
        (
            write_raw_tree(
                &root,
                &[
                    ("40000", b"links".as_slice(), link_tree.as_str()),
                    ("100644", b"tracked.txt".as_slice(), old_blob.as_str()),
                ],
            ),
            write_raw_tree(
                &root,
                &[("100644", b"tracked.txt".as_slice(), new_blob.as_str())],
            ),
        )
    } else {
        (
            write_raw_tree(
                &root,
                &[("100644", b"tracked.txt".as_slice(), old_blob.as_str())],
            ),
            write_raw_tree(
                &root,
                &[
                    ("40000", b"links".as_slice(), link_tree.as_str()),
                    ("100644", b"tracked.txt".as_slice(), new_blob.as_str()),
                ],
            ),
        )
    };
    let parent_text = store_commit(&root, &parent_tree, None, "missing-link base");
    let head_text = store_commit(&root, &head_tree, Some(&parent_text), "missing-link head");
    point_head(&root, &head_text);
    let parent = exact_oid(parent_text.as_bytes()).expect("missing-link parent oid");
    let head = exact_oid(head_text.as_bytes()).expect("missing-link head oid");
    let parent_tree_oid = exact_oid(parent_tree.as_bytes()).expect("missing-link parent tree oid");
    let head_tree_oid = exact_oid(head_tree.as_bytes()).expect("missing-link head tree oid");
    let missing_object = exact_oid(missing_oid.as_bytes()).expect("missing-link object oid");
    let layout = layout_for(&root);
    let interrupted = AtomicBool::new(false);
    let memory = MemoryBudget::new(4 * 1024 * 1024);
    let deadline = Instant::now() + Duration::from_secs(30);

    let probe = access_probe::arm();
    forbid_opaque("links/current");
    forbid_target("../../missing-canary.txt");
    forbid_target("../missing-canary.txt");
    access_probe::forbid_object(missing_object);
    let mut observation = Observation::open_scoped(
        &layout,
        StateDirOrigin::RepositoryLocal,
        deadline,
        &interrupted,
        4 * 1024 * 1024,
        64 * 1024 * 1024,
        &memory,
    )
    .expect("open missing-link observation");
    let changes = observation
        .observe_changed_files(
            head,
            parent,
            ChangedFileLimits {
                rows: 100,
                path_bytes: 100 * 1024,
            },
        )
        .expect("missing-link changed files");
    assert_eq!(changes.files().len(), 1);
    assert_eq!(changes.files()[0].kind, ChangedFileKind::Modified);
    assert_eq!(changes.files()[0].path(), "tracked.txt");
    assert_eq!(changes.total, Some(2));
    assert_eq!(changes.omitted, Some(1));
    assert!(matches!(
        changes.completeness,
        ChangedFileCompleteness::Partial {
            entries_omitted: true,
            ..
        }
    ));
    let parent_evidence = observation
        .attestation_evidence_for_tree(parent, parent_tree_oid)
        .expect("missing-link parent evidence");
    let head_evidence = observation
        .attestation_evidence_for_tree(head, head_tree_oid)
        .expect("missing-link head evidence");
    if parent_only {
        assert!(matches!(
            parent_evidence,
            AttestationEvidence::Opaque { base, tree, count: 1, .. }
                if base == parent && tree == parent_tree_oid
        ));
        assert_eq!(head_evidence, AttestationEvidence::Ordinary);
    } else {
        assert_eq!(parent_evidence, AttestationEvidence::Ordinary);
        assert!(matches!(
            head_evidence,
            AttestationEvidence::Opaque { base, tree, count: 1, .. }
                if base == head && tree == head_tree_oid
        ));
    }
    assert!(
        access_probe::violations().is_empty(),
        "missing-link violations: {:?}",
        access_probe::violations()
    );
    assert_eq!(access_probe::denied_object_count(), 0);
    for call in access_probe::fs_calls() {
        assert!(
            !call
                .path
                .strip_prefix("links/current")
                .is_some_and(|tail| tail.is_empty() || tail.starts_with('/')),
            "missing-link fixture accessed {}",
            call.path
        );
        assert!(
            !call.path.contains("missing-canary"),
            "missing-link fixture touched canary path {}",
            call.path
        );
    }
    for call in access_probe::object_calls() {
        assert_ne!(call.id, missing_object);
    }
    drop(observation);
    drop(probe);
    assert_object_absent(&root, &missing_oid);
}

fn absent_gitlink_case() {
    let outer = tempfile::tempdir().expect("create absent gitlink tempdir");
    let root = physical_root(&outer).join("repo");
    std::fs::create_dir_all(root.join("modules")).expect("create absent gitlink parent");
    init_repo(&root);
    let blob = store_blob(&root, b"ordinary tracked\n");
    std::fs::write(root.join("tracked.txt"), b"ordinary tracked\n")
        .expect("write absent gitlink tracked file");
    let gitlink_text = "4444444444444444444444444444444444444444".to_owned();
    assert_object_absent(&root, &gitlink_text);
    stage_entry(&root, "160000", &gitlink_text, "modules/missing");
    stage_entry(&root, "100644", &blob, "tracked.txt");
    let tree_text = git_text(&root, &["write-tree"]);
    let tree = exact_oid(tree_text.as_bytes()).expect("absent gitlink tree oid");
    let head_text = store_commit(&root, &tree_text, None, "absent gitlink fixture");
    point_head(&root, &head_text);
    let head = exact_oid(head_text.as_bytes()).expect("absent gitlink head oid");
    let gitlink_object = exact_oid(gitlink_text.as_bytes()).expect("absent gitlink oid");
    let layout = layout_for(&root);
    let snapshot = empty_snapshot(&head.to_string());
    let limits = InventoryLimits {
        entries: 4_096,
        directories: 4_096,
    };
    let interrupted = AtomicBool::new(false);
    let memory = MemoryBudget::new(4 * 1024 * 1024);
    let deadline = Instant::now() + Duration::from_secs(30);

    let probe = access_probe::arm();
    forbid_opaque("modules/missing");
    access_probe::forbid_object(gitlink_object);
    let mut observation = Observation::open_scoped(
        &layout,
        StateDirOrigin::RepositoryLocal,
        deadline,
        &interrupted,
        4 * 1024 * 1024,
        64 * 1024 * 1024,
        &memory,
    )
    .expect("open absent gitlink observation");
    let walk = observation
        .match_staged_tree(tree)
        .expect("absent gitlink staged match");
    assert_eq!(walk.files(), 1);
    assert_eq!(walk.opaque_count(), 1);
    drop(walk);
    let entries = observation
        .test_opaque_entries_for_tree(tree)
        .expect("absent gitlink opaque entries");
    assert_eq!(
        entries.exact_kind(b"modules/missing"),
        Some(OpaqueKind::Gitlink)
    );
    let symlinks = observation
        .observe_local_git_config()
        .expect("local git config")
        .symlinks;
    let opaque = OpaqueDiscovery {
        entries: &entries,
        symlinks,
    };
    let discovery = observation.test_observe_discovery(&snapshot, &layout, Some(&opaque));
    assert_eq!(discovery.err(), Some("discovery-unsupported-entry-kind"));
    let inventory = observation.observe_worktree_inventory(tree, limits);
    assert_eq!(inventory.err(), Some(InventoryError::TrackedNamespace));
    assert!(
        access_probe::violations().is_empty(),
        "absent gitlink violations: {:?}",
        access_probe::violations()
    );
    assert_eq!(access_probe::denied_object_count(), 0);
    for call in access_probe::fs_calls() {
        assert!(
            !call
                .path
                .strip_prefix("modules/missing")
                .is_some_and(|tail| tail.is_empty() || tail.starts_with('/')),
            "absent gitlink fixture accessed {}",
            call.path
        );
    }
    for call in access_probe::object_calls() {
        assert_ne!(call.id, gitlink_object);
    }
    drop(observation);
    drop(probe);
}

struct PolicyFixture {
    root: PathBuf,
    tree: ObjectId,
    head: ObjectId,
    link_blob: ObjectId,
    target: String,
}

fn build_policy_fixture(outer: &tempfile::TempDir, file_path: &str) -> PolicyFixture {
    let outer_root = physical_root(outer);
    let root = outer_root.join("repo");
    let parent = root
        .join(file_path)
        .parent()
        .expect("policy fixture parent")
        .to_path_buf();
    std::fs::create_dir_all(&parent).expect("create policy fixture parent");
    init_repo(&root);
    let depth = file_path.matches('/').count() + 1;
    let target = format!("{}canary.txt", "../".repeat(depth));
    let canary = outer_root.join("canary.txt");
    std::fs::write(&canary, b"POLICY-CANARY-0709").expect("write policy canary");
    let physical = root.join(file_path);
    #[cfg(target_os = "linux")]
    std::os::unix::fs::symlink(&target, &physical).expect("create linux policy symlink");
    #[cfg(windows)]
    std::fs::write(&physical, target.as_bytes()).expect("write windows policy surrogate");
    let link_text = store_blob(&root, target.as_bytes());
    let link_blob = exact_oid(link_text.as_bytes()).expect("policy link blob oid");
    let tracked = store_blob(&root, b"policy tracked\n");
    std::fs::write(root.join("tracked.txt"), b"policy tracked\n")
        .expect("write policy tracked file");
    stage_entry(&root, "120000", &link_text, file_path);
    stage_entry(&root, "100644", &tracked, "tracked.txt");
    let tree_text = git_text(&root, &["write-tree"]);
    let tree = exact_oid(tree_text.as_bytes()).expect("policy tree oid");
    let head_text = store_commit(&root, &tree_text, None, "policy fixture");
    point_head(&root, &head_text);
    let head = exact_oid(head_text.as_bytes()).expect("policy head oid");
    PolicyFixture {
        root,
        tree,
        head,
        link_blob,
        target,
    }
}

#[test]
fn baseline_discovery_and_inventory_refuse_opaque_policy_inputs_without_reading_them() {
    let limits = InventoryLimits {
        entries: 4_096,
        directories: 4_096,
    };
    for file_path in [".gitignore", ".ignore", "sub/.gitignore"] {
        let outer = tempfile::tempdir().expect("create policy fixture tempdir");
        let fixture = build_policy_fixture(&outer, file_path);
        let layout = layout_for(&fixture.root);
        let snapshot = empty_snapshot(&fixture.head.to_string());
        let interrupted = AtomicBool::new(false);
        let memory = MemoryBudget::new(4 * 1024 * 1024);
        let deadline = Instant::now() + Duration::from_secs(30);
        let probe = access_probe::arm();
        forbid_opaque(file_path);
        forbid_target(&fixture.target);
        access_probe::forbid_object(fixture.link_blob);
        let mut observation = Observation::open_scoped(
            &layout,
            StateDirOrigin::RepositoryLocal,
            deadline,
            &interrupted,
            4 * 1024 * 1024,
            64 * 1024 * 1024,
            &memory,
        )
        .expect("open policy fixture observation");
        let entries = observation
            .test_opaque_entries_for_tree(fixture.tree)
            .expect("policy opaque entries");
        assert_eq!(
            entries.exact_kind(file_path.as_bytes()),
            Some(OpaqueKind::Link)
        );
        let symlinks = observation
            .observe_local_git_config()
            .expect("local git config")
            .symlinks;
        let opaque = OpaqueDiscovery {
            entries: &entries,
            symlinks,
        };
        access_probe::reset();
        let discovery = observation.test_observe_discovery(&snapshot, &layout, Some(&opaque));
        assert_eq!(
            discovery.err(),
            Some("opaque-policy-input"),
            "discovery did not refuse opaque {file_path}"
        );
        assert!(
            !touched_fs_path(file_path),
            "discovery touched opaque policy path {file_path}"
        );
        assert!(
            access_probe::violations().is_empty(),
            "{file_path}: {:?}",
            access_probe::violations()
        );
        access_probe::reset();
        let inventory = observation.observe_worktree_inventory(fixture.tree, limits);
        assert_eq!(
            inventory.err(),
            Some(InventoryError::Unsupported("opaque-policy-input")),
            "inventory did not refuse opaque {file_path}"
        );
        assert!(
            !touched_fs_path(file_path),
            "inventory touched opaque policy path {file_path}"
        );
        assert!(
            access_probe::violations().is_empty(),
            "{file_path}: {:?}",
            access_probe::violations()
        );
        drop(observation);
        drop(probe);
    }

    for file_path in [".gitattributes", "sub/.gitattributes"] {
        let outer = tempfile::tempdir().expect("create attributes fixture tempdir");
        let fixture = build_policy_fixture(&outer, file_path);
        let layout = layout_for(&fixture.root);
        let snapshot = empty_snapshot(&fixture.head.to_string());
        let interrupted = AtomicBool::new(false);
        let memory = MemoryBudget::new(4 * 1024 * 1024);
        let deadline = Instant::now() + Duration::from_secs(30);
        let probe = access_probe::arm();
        forbid_opaque(file_path);
        forbid_target(&fixture.target);
        access_probe::forbid_object(fixture.link_blob);
        let mut observation = Observation::open_scoped(
            &layout,
            StateDirOrigin::RepositoryLocal,
            deadline,
            &interrupted,
            4 * 1024 * 1024,
            64 * 1024 * 1024,
            &memory,
        )
        .expect("open attributes fixture observation");
        let entries = observation
            .test_opaque_entries_for_tree(fixture.tree)
            .expect("attributes opaque entries");
        assert_eq!(
            entries.exact_kind(file_path.as_bytes()),
            Some(OpaqueKind::Link)
        );
        let symlinks = observation
            .observe_local_git_config()
            .expect("local git config")
            .symlinks;
        let opaque = OpaqueDiscovery {
            entries: &entries,
            symlinks,
        };
        access_probe::reset();
        let discovery = observation
            .test_observe_discovery(&snapshot, &layout, Some(&opaque))
            .expect("discovery admits opaque attributes as an opaque entry");
        assert_eq!(discovery.membership.require_exact(), Ok(0));
        assert_only_observe_opaque_calls(file_path);
        assert!(
            access_probe::violations().is_empty(),
            "{file_path}: {:?}",
            access_probe::violations()
        );
        access_probe::reset();
        let inventory = observation
            .observe_worktree_inventory(fixture.tree, limits)
            .expect("inventory admits opaque attributes as an opaque entry");
        assert_eq!(inventory.untracked_files, 0);
        assert_only_observe_opaque_calls(file_path);
        assert!(
            access_probe::violations().is_empty(),
            "{file_path}: {:?}",
            access_probe::violations()
        );
        access_probe::reset();
        let attributes = observation.observe_tracked_attribute_witness(fixture.tree);
        assert_eq!(
            attributes.err(),
            Some(TrackedAttributeError::PolicyInput("opaque-policy-input")),
            "tracked attributes did not refuse opaque {file_path}"
        );
        assert!(
            !touched_fs_path(file_path),
            "tracked attributes touched opaque policy path {file_path}"
        );
        assert!(
            access_probe::violations().is_empty(),
            "{file_path}: {:?}",
            access_probe::violations()
        );
        drop(observation);
        drop(probe);
    }

    // A verified strict tree refuses `.ledgerful` components, so synthetic
    // entries pin the defensive config refusal before any read.
    let outer = tempfile::tempdir().expect("create synthetic config tempdir");
    let root = physical_root(&outer).join("repo");
    std::fs::create_dir_all(&root).expect("create synthetic config repo");
    init_repo(&root);
    let blob = store_blob(&root, b"synthetic config\n");
    std::fs::write(root.join("tracked.txt"), b"synthetic config\n")
        .expect("write synthetic config tracked file");
    stage_entry(&root, "100644", &blob, "tracked.txt");
    let tree_text = git_text(&root, &["write-tree"]);
    let head_text = store_commit(&root, &tree_text, None, "synthetic config fixture");
    point_head(&root, &head_text);
    let head = exact_oid(head_text.as_bytes()).expect("synthetic config head oid");
    let layout = layout_for(&root);
    let snapshot = empty_snapshot(&head.to_string());
    let synthetic_oid =
        exact_oid(b"abababababababababababababababababababab").expect("synthetic entry oid");
    let entries = OpaqueEntries::test_entries(&[(
        b".ledgerful/config.toml".as_slice(),
        OpaqueKind::Link,
        synthetic_oid,
    )]);
    let interrupted = AtomicBool::new(false);
    let memory = MemoryBudget::new(4 * 1024 * 1024);
    let deadline = Instant::now() + Duration::from_secs(30);
    let probe = access_probe::arm();
    forbid_opaque(".ledgerful/config.toml");
    access_probe::forbid_object(synthetic_oid);
    let mut observation = Observation::open_scoped(
        &layout,
        StateDirOrigin::RepositoryLocal,
        deadline,
        &interrupted,
        4 * 1024 * 1024,
        64 * 1024 * 1024,
        &memory,
    )
    .expect("open synthetic config observation");
    let symlinks = observation
        .observe_local_git_config()
        .expect("local git config")
        .symlinks;
    let opaque = OpaqueDiscovery {
        entries: &entries,
        symlinks,
    };
    access_probe::reset();
    let discovery = observation.test_observe_discovery(&snapshot, &layout, Some(&opaque));
    assert_eq!(discovery.err(), Some("opaque-policy-input"));
    assert!(
        !touched_fs_path(".ledgerful/config.toml"),
        "discovery touched opaque config path"
    );
    assert!(
        access_probe::violations().is_empty(),
        "{:?}",
        access_probe::violations()
    );
    drop(observation);
    drop(probe);
}
