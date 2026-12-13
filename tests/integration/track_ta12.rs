use crate::common::{git_add_and_commit, run_cli_isolated, setup_git_repo};
use ledgerful::state::layout::Layout;
use ledgerful::state::reports::{
    LATEST_IMPACT_REPORT, LatestImpactReport, read_latest_impact_report,
};
use std::fs;
use tempfile::tempdir;

#[test]
fn test_scan_clean_tree_writes_tombstone() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    fs::write(root.join("file.txt"), "hello").unwrap();
    git_add_and_commit(root, "initial");

    let (_out, err, code) = run_cli_isolated(root, &["scan"]);
    assert_eq!(code, 0, "scan failed: {err}");

    let layout = Layout::new(root.to_str().unwrap());
    let report = read_latest_impact_report(&layout).unwrap();
    assert!(
        report.is_some(),
        "scan on clean tree should write a clean-tree tombstone"
    );

    match report.unwrap() {
        LatestImpactReport::CleanTree(tombstone) => {
            assert_eq!(tombstone.status, "clean_tree");
            assert!(tombstone.tree_clean);
            assert!(!tombstone.timestamp_utc.is_empty());
        }
        LatestImpactReport::Packet(_) => {
            panic!("expected clean-tree tombstone, got full packet")
        }
    }
}

#[test]
fn test_scan_dirty_tree_does_not_write_tombstone() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    // Source file: 0227 auto-detect would skip latest-impact.json for docs-shaped
    // dirty trees (`.txt`/`.md`). This test asserts the durable packet write.
    fs::write(root.join("file.rs"), "fn hello() {}").unwrap();
    git_add_and_commit(root, "initial");

    let layout = Layout::new(root.to_str().unwrap());

    // Pre-populate with a full packet by making the tree dirty and running
    // scan --impact.
    fs::write(root.join("file.rs"), "fn hello() { /* dirty */ }").unwrap();
    let (_out, err, code) = run_cli_isolated(root, &["scan", "--impact", "--timeout", "0"]);
    assert_eq!(code, 0, "scan --impact --timeout 0 failed: {err}");
    let original_report = read_latest_impact_report(&layout)
        .unwrap()
        .expect("impact report should exist");
    match &original_report {
        LatestImpactReport::Packet(_) => {}
        LatestImpactReport::CleanTree(_) => {
            panic!("original report should be a full packet for a dirty tree scan")
        }
    }

    // Now dirty the tree again and run scan without --impact. The existing
    // impact report must be left unchanged.
    fs::write(root.join("file.rs"), "fn hello() { /* dirty again */ }").unwrap();
    let report_path = layout.reports_dir().join(LATEST_IMPACT_REPORT);
    let report_bytes_before_scan = fs::read(&report_path).expect("impact report should exist");
    let (_out, err, code) = run_cli_isolated(root, &["scan"]);
    assert_eq!(code, 0, "scan failed: {err}");

    let report_bytes_after_scan = fs::read(&report_path).expect("impact report should remain");
    assert_eq!(
        report_bytes_after_scan, report_bytes_before_scan,
        "dirty-tree scan without --impact must preserve the exact impact report bytes"
    );

    let new_report = read_latest_impact_report(&layout).unwrap().unwrap();
    match new_report {
        LatestImpactReport::Packet(_) => {}
        LatestImpactReport::CleanTree(_) => {
            panic!(
                "dirty-tree scan without --impact should not overwrite with a clean-tree tombstone"
            )
        }
    }
}
