use crate::common::{DirGuard, git_add_and_commit, setup_git_repo};
use ledgerful::commands::init::execute_init;
use ledgerful::commands::update::execute_update;
use std::fs;
use tempfile::tempdir;

#[test]
fn update_dry_run_reports_available_version() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    git_add_and_commit(root, "initial");

    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();

    // dry_run=true with --migrate should only print what would be done
    let result = execute_update(true, false, false, false, false, true, false);
    assert!(result.is_ok());
}

#[cfg(windows)]
#[test]
fn ordinary_startup_preserves_release_recovery_copy() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("README.md"), "Windows update recovery fixture\n").unwrap();
    git_add_and_commit(root, "initial");
    let home = crate::common::synthetic_home(root);
    let installed = root.join("ledgerful.exe");
    let recovery = root.join("ledgerful.release-recovery.exe");
    let legacy = root.join("ledgerful.old.exe");
    fs::copy(env!("CARGO_BIN_EXE_ledgerful"), &installed).unwrap();
    fs::write(&recovery, b"recovery witness").unwrap();
    fs::write(&legacy, b"legacy cleanup witness").unwrap();

    let mut command = std::process::Command::new(&installed);
    crate::common::isolate_cli_env(&mut command, &home);
    let output = command
        .current_dir(root)
        .env("LEDGERFUL_NO_NETWORK", "1")
        .arg("init")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        !legacy.exists(),
        "normal startup should run the legacy sweep"
    );
    assert_eq!(fs::read(&recovery).unwrap(), b"recovery witness");
}
