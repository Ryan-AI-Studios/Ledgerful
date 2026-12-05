use miette::{Result, miette};
use rusqlite::backup::{Backup, StepResult};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default bound on waiting for a busy or locked source during a backup.
pub(crate) const DEFAULT_BACKUP_DEADLINE: Duration = Duration::from_secs(5);

/// Pause between backup steps when the source reports busy or locked.
const BUSY_PAUSE: Duration = Duration::from_millis(50);

/// How many times a verified backup is retaken when the live ledger changed
/// while it was being copied.
const VERIFIED_BACKUP_ATTEMPTS: usize = 3;

/// Create a WAL-safe, integrity-checked backup of the ledger database.
///
/// Uses SQLite's Online Backup API (`rusqlite::backup::Backup`) over a live connection.
/// The copy must reach `Done` within [`DEFAULT_BACKUP_DEADLINE`]; a partial file is
/// removed. After the backup is written, we open it read-only and run
/// `PRAGMA integrity_check`. The operation aborts with an actionable error if the
/// backup is incomplete or corrupt.
pub(crate) fn backup_ledger_db(
    src_conn: &rusqlite::Connection,
    db_path: &Path,
) -> Result<std::path::PathBuf> {
    backup_ledger_db_with_deadline(src_conn, db_path, DEFAULT_BACKUP_DEADLINE)
}

/// How many distinct names a backup tries before giving up on a collision.
const BACKUP_NAME_ATTEMPTS: u32 = 16;

/// Backup names for one invocation: `{db}.{nanos}.bak`, then
/// `{db}.{nanos}-{n}.bak` if that name is already taken.
fn backup_paths_for(db_path: &Path) -> impl Iterator<Item = PathBuf> {
    let timestamp = nanos_since_epoch();
    let base_name = db_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ledger.db")
        .to_string();
    // Test-only redirect. Unset, the backup stays beside the database.
    let parent = std::env::var("LEDGERFUL_TEST_BACKUP_DIR")
        .ok()
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| db_path.parent().unwrap_or(Path::new(".")).to_path_buf());
    (0..BACKUP_NAME_ATTEMPTS).map(move |n| {
        if n == 0 {
            parent.join(format!("{base_name}.{timestamp}.bak"))
        } else {
            parent.join(format!("{base_name}.{timestamp}-{n}.bak"))
        }
    })
}

const COMPANION_SUFFIXES: [&str; 3] = ["-journal", "-wal", "-shm"];

fn companion(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Remove a backup file this invocation reserved, and its journal
/// companions (absent when the name was reserved), ignoring absence.
pub(crate) fn remove_backup_files(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in COMPANION_SUFFIXES {
        let _ = std::fs::remove_file(companion(path, suffix));
    }
}

/// Reserve a backup name: create the file exclusively, and only where no
/// journal companion exists. A taken name is skipped, never opened.
fn reserve_backup_path(candidates: &mut dyn Iterator<Item = PathBuf>) -> Result<PathBuf> {
    let mut last = None;
    for path in candidates {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => {
                drop(file);
                if COMPANION_SUFFIXES
                    .iter()
                    .any(|suffix| companion(&path, suffix).exists())
                {
                    let _ = std::fs::remove_file(&path);
                    last = Some(path);
                    continue;
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(path),
            Err(e) => {
                return Err(miette!(
                    "Could not create the backup file {}: {}",
                    path.display(),
                    e
                ));
            }
        }
    }
    Err(miette!(
        "Could not find an unused backup file name{}",
        last.map(|p| format!(" (last tried {})", p.display()))
            .unwrap_or_default()
    ))
}

fn backup_ledger_db_with_deadline(
    src_conn: &rusqlite::Connection,
    db_path: &Path,
    deadline: Duration,
) -> Result<std::path::PathBuf> {
    backup_to_candidates(src_conn, &mut backup_paths_for(db_path), deadline)
}

/// Back up into the first candidate path that can be reserved exclusively.
fn backup_to_candidates(
    src_conn: &rusqlite::Connection,
    candidates: &mut dyn Iterator<Item = PathBuf>,
    deadline: Duration,
) -> Result<std::path::PathBuf> {
    let backup_path = reserve_backup_path(candidates)?;

    // Online Backup API copies the live database into a new file.
    let copied = (|| -> Result<()> {
        // The reserved file is empty and ours; never create or follow another.
        let mut dst = rusqlite::Connection::open_with_flags(
            &backup_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| {
            miette!(
                "Failed to open backup database at {}: {}",
                backup_path.display(),
                e
            )
        })?;
        {
            let backup = Backup::new(src_conn, &mut dst)
                .map_err(|e| miette!("Failed to initialize SQLite online backup: {}", e))?;
            run_backup_to_done(&backup, deadline)?;
        }
        // The copy inherits the source's WAL mode; a rollback-journal backup is
        // one self-contained file and leaves no -wal/-shm after a reopen.
        dst.execute_batch("PRAGMA journal_mode = DELETE;")
            .map_err(|e| miette!("Failed to finalize backup database: {}", e))?;
        dst.close()
            .map_err(|(_, e)| miette!("Failed to close backup database: {}", e))
    })();
    if let Err(e) = copied {
        remove_backup_files(&backup_path);
        return Err(e);
    }

    // Verify the backup is openable and passes integrity_check before any mutation.
    let integrity = match verify_backup_integrity(&backup_path) {
        Ok(ok) => ok,
        Err(e) => {
            remove_backup_files(&backup_path);
            return Err(miette!(
                "Backup integrity check failed for {}: {}",
                backup_path.display(),
                e
            ));
        }
    };
    if !integrity {
        return Err(miette!(
            "Backup at {} failed PRAGMA integrity_check. Refusing to mutate the ledger.",
            backup_path.display()
        ));
    }

    Ok(backup_path)
}

/// Step an online backup until SQLite reports `Done`.
///
/// `More` continues immediately; `Busy`/`Locked` wait [`BUSY_PAUSE`] until
/// `deadline` has elapsed, then fail. Success requires `Done`: an unfinished
/// backup is never reported as complete.
pub(crate) fn run_backup_to_done(backup: &Backup<'_, '_>, deadline: Duration) -> Result<()> {
    let start = Instant::now();
    loop {
        let step = backup
            .step(-1)
            .map_err(|e| miette!("SQLite online backup failed: {}", e))?;
        match step {
            StepResult::Done => return Ok(()),
            StepResult::More => continue,
            // Busy, Locked, and any future transient variant.
            _ => {
                if start.elapsed() >= deadline {
                    return Err(miette!(
                        "SQLite online backup could not finish within {} ms: the database is busy or locked. Retry when other Ledgerful commands have finished.",
                        deadline.as_millis()
                    ));
                }
                std::thread::sleep(BUSY_PAUSE);
            }
        }
    }
}

/// A completed, reopened and verified backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BackupReceipt {
    pub path: PathBuf,
}

/// Ledger sentinel: counts and max ids of the signed ledger plus the chain head.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LedgerSentinel {
    transactions: (i64, Option<i64>),
    entries: (i64, Option<i64>),
    chain_head: Option<String>,
}

fn read_sentinel(conn: &rusqlite::Connection) -> Result<LedgerSentinel> {
    let count_max = |sql: &str| -> Result<(i64, Option<i64>)> {
        conn.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| miette!("Failed to read the ledger sentinel: {}", e))
    };
    let transactions = count_max("SELECT COUNT(*), MAX(rowid) FROM transactions")?;
    let entries = count_max("SELECT COUNT(*), MAX(id) FROM ledger_entries")?;
    let chain_head = conn
        .query_row(
            "SELECT latest_entry_hash || '|' || length || '|' || COALESCE(head_signature, '') FROM chain_head WHERE id = 1",
            [],
            |row| row.get::<_, String>(0),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(miette!("Failed to read the chain head sentinel: {}", other)),
        })?;
    Ok(LedgerSentinel {
        transactions,
        entries,
        chain_head,
    })
}

fn user_version(conn: &rusqlite::Connection) -> Result<i64> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|e| miette!("Failed to read the schema version: {}", e))
}

/// Take a completed backup of `src_conn` and prove it holds the live ledger.
///
/// The live sentinel is read immediately before and after the copy. When it
/// changed (a concurrent commit), the superseded backup is deleted and the
/// backup retaken, up to three attempts. The reopened backup must pass
/// `integrity_check`, carry the live `user_version`, and match the sentinel.
pub(crate) fn backup_ledger_db_verified(
    src_conn: &rusqlite::Connection,
    db_path: &Path,
    deadline: Duration,
) -> Result<BackupReceipt> {
    backup_verified_with(src_conn, db_path, deadline, &mut |_| Ok(()))
}

fn backup_verified_with(
    src_conn: &rusqlite::Connection,
    db_path: &Path,
    deadline: Duration,
    after_copy: &mut dyn FnMut(usize) -> Result<()>,
) -> Result<BackupReceipt> {
    let live_version = user_version(src_conn)?;
    for attempt in 0..VERIFIED_BACKUP_ATTEMPTS {
        let before = read_sentinel(src_conn)?;
        let path = backup_ledger_db_with_deadline(src_conn, db_path, deadline)?;
        if let Err(e) = after_copy(attempt) {
            remove_backup_files(&path);
            return Err(e);
        }
        let after = match read_sentinel(src_conn) {
            Ok(s) => s,
            Err(e) => {
                remove_backup_files(&path);
                return Err(e);
            }
        };
        if before != after {
            remove_backup_files(&path);
            continue;
        }
        let checked = (|| -> Result<()> {
            let bak = rusqlite::Connection::open_with_flags(
                &path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(|e| miette!("Could not reopen the backup: {}", e))?;
            let version = user_version(&bak)?;
            if version != live_version {
                return Err(miette!(
                    "Backup schema version {version} does not match the live database ({live_version})."
                ));
            }
            if read_sentinel(&bak)? != before {
                return Err(miette!(
                    "Backup does not contain the live ledger (sentinel mismatch)."
                ));
            }
            Ok(())
        })();
        if let Err(e) = checked {
            remove_backup_files(&path);
            return Err(miette!("Backup verification failed: {}", e));
        }
        return Ok(BackupReceipt { path });
    }
    Err(miette!(
        "The ledger changed during each of {VERIFIED_BACKUP_ATTEMPTS} backup attempts. Retry when other Ledgerful commands have finished. Nothing was changed."
    ))
}

pub(crate) fn verify_backup_integrity(backup_path: &Path) -> Result<bool> {
    let conn = rusqlite::Connection::open(backup_path)
        .map_err(|e| miette!("Could not open backup for integrity check: {}", e))?;
    let result: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|e| miette!("integrity_check query failed: {}", e))?;
    Ok(result.eq_ignore_ascii_case("ok"))
}

pub(crate) fn nanos_since_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn ledger_schema(conn: &Connection) {
        conn.execute_batch(
            "CREATE TABLE transactions (tx_id TEXT PRIMARY KEY, summary TEXT);
             CREATE TABLE ledger_entries (id INTEGER PRIMARY KEY AUTOINCREMENT, tx_id TEXT NOT NULL, summary TEXT NOT NULL);
             CREATE TABLE chain_head (id INTEGER PRIMARY KEY CHECK (id = 1), latest_entry_hash TEXT NOT NULL, length INTEGER NOT NULL, head_signature TEXT);
             PRAGMA user_version = 63;",
        )
        .expect("schema");
    }

    fn file_db(dir: &Path) -> (PathBuf, Connection) {
        let db = dir.join("ledger.db");
        let conn = Connection::open(&db).expect("open");
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;")
            .expect("wal");
        ledger_schema(&conn);
        (db, conn)
    }

    fn baks(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .expect("read dir")
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.to_string_lossy().ends_with(".bak"))
            .collect()
    }

    #[test]
    fn backup_verified__wal_only_row__present_in_backup() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (db, writer) = file_db(dir.path());
        writer
            .execute(
                "INSERT INTO transactions (tx_id, summary) VALUES ('tx-wal', 'only in wal')",
                [],
            )
            .expect("insert");
        let wal = dir.path().join("ledger.db-wal");
        assert!(
            std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0) > 0,
            "row must be committed to the WAL only"
        );
        let src = Connection::open(&db).expect("second connection");
        let receipt = backup_ledger_db_verified(&src, &db, Duration::from_secs(5)).expect("backup");
        let bak = Connection::open(&receipt.path).expect("open backup");
        let summary: String = bak
            .query_row(
                "SELECT summary FROM transactions WHERE tx_id = 'tx-wal'",
                [],
                |r| r.get(0),
            )
            .expect("WAL row in backup");
        assert_eq!(summary, "only in wal");
        let version: i64 = bak
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("version");
        assert_eq!(version, 63);
        drop(bak);
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut companion = receipt.path.as_os_str().to_owned();
            companion.push(suffix);
            assert!(
                !PathBuf::from(companion).exists(),
                "backup must be one self-contained file (found {suffix})"
            );
        }
        drop(writer);
    }

    #[test]
    fn backup__exclusive_lock__errs_at_deadline_without_bak() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("ledger.db");
        let holder = Connection::open(&db).expect("open");
        ledger_schema(&holder);
        holder
            .execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE;")
            .expect("exclusive");
        let src = Connection::open(&db).expect("src");
        src.busy_timeout(Duration::ZERO).expect("no busy wait");
        let start = Instant::now();
        let err = backup_ledger_db_with_deadline(&src, &db, Duration::from_millis(200))
            .expect_err("locked source must fail");
        let waited = start.elapsed();
        assert!(waited >= Duration::from_millis(200), "waited {waited:?}");
        assert!(waited < Duration::from_secs(30), "bounded wait {waited:?}");
        assert!(err.to_string().contains("busy or locked"), "{err}");
        assert!(baks(dir.path()).is_empty(), "no partial .bak left");
        // The verified variant refuses too, still without a backup.
        backup_ledger_db_verified(&src, &db, Duration::from_millis(200))
            .expect_err("verified backup refuses a locked source");
        assert!(baks(dir.path()).is_empty(), "no partial .bak left");
        holder.execute_batch("ROLLBACK;").expect("release");
    }

    #[test]
    fn backup_verified__sentinel_changes_every_attempt__fails_without_bak() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (db, writer) = file_db(dir.path());
        let mut attempts = 0usize;
        let err = backup_verified_with(&writer, &db, Duration::from_secs(5), &mut |n| {
            attempts += 1;
            writer
                .execute(
                    "INSERT INTO ledger_entries (tx_id, summary) VALUES (?1, 's')",
                    [format!("tx-{n}")],
                )
                .map_err(|e| miette!("{e}"))?;
            Ok(())
        })
        .expect_err("ever-changing ledger must fail");
        assert_eq!(attempts, VERIFIED_BACKUP_ATTEMPTS, "retries three times");
        assert!(err.to_string().contains("changed during"), "{err}");
        assert!(baks(dir.path()).is_empty(), "superseded backups deleted");
    }

    #[test]
    fn backup_verified__sentinel_changes_once__retries_and_keeps_one_bak() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (db, writer) = file_db(dir.path());
        let receipt = backup_verified_with(&writer, &db, Duration::from_secs(5), &mut |n| {
            if n == 0 {
                writer
                    .execute(
                        "INSERT INTO ledger_entries (tx_id, summary) VALUES ('late', 's')",
                        [],
                    )
                    .map_err(|e| miette!("{e}"))?;
            }
            Ok(())
        })
        .expect("second attempt succeeds");
        assert_eq!(baks(dir.path()), vec![receipt.path.clone()]);
        let bak = Connection::open(&receipt.path).expect("open");
        let n: i64 = bak
            .query_row("SELECT COUNT(*) FROM ledger_entries", [], |r| r.get(0))
            .expect("count");
        assert_eq!(n, 1, "retaken backup holds the concurrent commit");
    }

    /// Round 2 P2: an existing file at the chosen name is never overwritten
    /// or removed; the backup moves to the next candidate.
    #[test]
    fn backup__existing_destination__left_byte_identical() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_db, writer) = file_db(dir.path());
        let taken = dir.path().join("ledger.db.1.bak");
        let free = dir.path().join("ledger.db.2.bak");
        std::fs::write(&taken, b"earlier receipt").expect("pre-existing");
        let mut candidates = vec![taken.clone(), free.clone()].into_iter();
        let path = backup_to_candidates(&writer, &mut candidates, Duration::from_secs(5))
            .expect("backup to the free name");
        assert_eq!(path, free);
        assert_eq!(std::fs::read(&taken).expect("read"), b"earlier receipt");
    }

    #[test]
    fn backup__failure_with_existing_destination__leaves_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("ledger.db");
        let holder = Connection::open(&db).expect("open");
        ledger_schema(&holder);
        holder
            .execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE;")
            .expect("exclusive");
        let src = Connection::open(&db).expect("src");
        src.busy_timeout(Duration::ZERO).expect("no busy wait");
        let taken = dir.path().join("ledger.db.1.bak");
        std::fs::write(&taken, b"earlier receipt").expect("pre-existing");
        let mut candidates = vec![taken.clone(), dir.path().join("ledger.db.2.bak")].into_iter();
        backup_to_candidates(&src, &mut candidates, Duration::from_millis(100))
            .expect_err("locked source");
        assert_eq!(std::fs::read(&taken).expect("read"), b"earlier receipt");
        assert!(
            !dir.path().join("ledger.db.2.bak").exists(),
            "own partial removed"
        );
        holder.execute_batch("ROLLBACK;").expect("release");
    }
}
