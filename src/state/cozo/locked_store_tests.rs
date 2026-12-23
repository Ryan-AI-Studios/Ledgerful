//! A graph store that another connection holds (0741). The store waits five
//! seconds by itself; Ledgerful must not multiply that wait.

use crate::state::storage_cozo::CozoStorage;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn store(dir: &Path) -> PathBuf {
    let path = dir.join("ledger.cozo");
    drop(CozoStorage::new(&path).expect("create the store"));
    path
}

/// Blocks readers and writers of `path` until the connection ends.
fn hold(path: &Path) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(path).expect("second connection");
    conn.execute_batch("BEGIN EXCLUSIVE").expect("hold");
    conn
}

#[test]
fn open_of_a_locked_store_fails_after_one_wait() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = store(dir.path());
    let holder = hold(&path);
    let start = Instant::now();
    let error = match CozoStorage::new_read_only(&path) {
        Ok(_) => panic!("the store is locked"),
        Err(error) => format!("{error:?}"),
    };
    // Four stacked waits would take 20 seconds.
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "{:?}",
        start.elapsed()
    );
    assert!(error.contains("locked"), "{error}");
    drop(holder);
    CozoStorage::new_read_only(&path).expect("open after the lock is gone");
}

#[test]
fn open_waits_for_a_short_lock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = store(dir.path());
    let holder = hold(&path);
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        drop(holder);
    });
    CozoStorage::new_read_only(&path).expect("the store is free within the wait");
    release.join().expect("holder");
}

/// Another process that writes keeps writers out, but not a command that opens
/// the store for writing and has nothing to create.
#[test]
fn a_writable_open_does_not_wait_for_a_writer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = store(dir.path());
    let writer = rusqlite::Connection::open(&path).expect("second connection");
    writer.execute_batch("BEGIN IMMEDIATE").expect("write lock");
    let storage = CozoStorage::new(&path).expect("open beside a writer");
    let relations = storage.get_relations().expect("read beside a writer");
    assert!(relations.iter().any(|name| name == "node"), "{relations:?}");

    let put =
        "?[id, label, category, risk_score, metadata] <- [['a', 'a', 'File', 0.0, null]] :put node";
    let start = Instant::now();
    let error = match storage.run_script(put) {
        Ok(_) => panic!("the other connection holds the write lock"),
        Err(error) => format!("{error:?}"),
    };
    assert!(error.contains("locked"), "{error}");
    assert!(
        start.elapsed() >= Duration::from_secs(4),
        "{:?}",
        start.elapsed()
    );
    drop(writer);
    storage
        .run_script(put)
        .expect("write after the lock is gone");
}
