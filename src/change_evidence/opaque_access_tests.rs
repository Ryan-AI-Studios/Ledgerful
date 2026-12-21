//! Positive controls for the test-only access probe at shared boundaries.

use super::access_probe::{self, FsOp, ViolationKind};
use super::buffer::MemoryBudget;
use super::contained::{ContainedRoot, ReadBudget, ReadError};
use super::git::{self, exact_oid};
use super::pack::Work;
use super::pack_store::Observation;
use gix::objs::Kind;
use std::path::PathBuf;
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
