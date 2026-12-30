//! What to say when the project's `ledger.db` is damaged (0851).
//!
//! An error text that names damage is only a reason to look. The advice is
//! given only when the file itself fails a check that writes nothing to the
//! database and creates no file beside it. Nothing is repaired here.

use crate::state::layout::get_layout_or_cwd_if_not_git;
use miette::{IntoDiagnostic, Result, miette};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The two texts by which SQLite reports a damaged file.
const DAMAGE_TEXTS: [&str; 2] = ["file is not a database", "database disk image is malformed"];
/// Every SQLite 3 database starts with these bytes.
const HEADER_MAGIC: &[u8] = b"SQLite format 3\0";
/// A database that stays locked this long is left unjudged.
const BUSY_TIMEOUT: Duration = Duration::from_millis(200);

/// The `help:` text for a failed command, when its error names damage and the
/// project's own database really is damaged. Any other error costs a look at
/// its text and nothing else.
pub fn damaged_database_help(error: &miette::Report) -> Option<String> {
    let names_damage = error.chain().any(|cause| {
        let text = cause.to_string();
        DAMAGE_TEXTS.iter().any(|damage| text.contains(damage))
    });
    if !names_damage {
        return None;
    }
    let layout = get_layout_or_cwd_if_not_git().ok()?;
    let db = layout.state_subdir().join("ledger.db");
    let db = db.as_std_path();
    if !is_damaged(db) {
        return None;
    }
    // Absolute, and with the separators of this system.
    let db = std::path::absolute(db).unwrap_or_else(|_| db.to_path_buf());
    Some(help_text(&db, newest_backup(&db).as_deref()))
}

/// Keep the damaged file and its companions, then put a copy in its place or
/// make a new database. The companions move too: SQLite could apply an old
/// `-wal` to a restored file.
fn help_text(db: &Path, backup: Option<&Path>) -> String {
    let damaged = format!("The project database is damaged: \"{}\".", db.display());
    let keep = "Move ledger.db out of that folder and keep it, \
                with ledger.db-wal and ledger.db-shm if they exist.";
    match backup {
        Some(backup) => format!(
            "{damaged} A backup lies beside it: \"{}\". {keep} Then copy the backup there as \
             ledger.db (it lacks later records), or run `ledgerful index` to make a new database \
             without the recorded transactions.",
            backup.display()
        ),
        None => format!(
            "{damaged} {keep} If you have your own copy, put it there as ledger.db. If not, run \
             `ledgerful index` to make a new database, without the transactions recorded in the \
             damaged one."
        ),
    }
}

/// The newest `ledger.db.*.bak` beside `db` that at least starts like a
/// database: the crash that damaged the one may have blanked the other.
fn newest_backup(db: &Path) -> Option<PathBuf> {
    let prefix = format!("{}.", db.file_name()?.to_str()?);
    std::fs::read_dir(db.parent()?)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".bak"))
        })
        .map(|entry| entry.path())
        .filter(|path| read_header(path).is_ok_and(|header| header.starts_with(HEADER_MAGIC)))
        .max_by_key(|path| {
            std::fs::metadata(path)
                .and_then(|meta| meta.modified())
                .ok()
        })
}

/// The fixed header of a database file.
fn read_header(path: &Path) -> std::io::Result<[u8; 100]> {
    let mut header = [0u8; 100];
    File::open(path)?.read_exact(&mut header)?;
    Ok(header)
}

fn companion(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn has_bytes(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.len() > 0)
}

/// `true` only when the file is shown to be damaged. A missing, empty, locked
/// or unreadable database is not.
fn is_damaged(db: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(db) else {
        return false;
    };
    // An empty file is a new database to SQLite.
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    // With frames in the `-wal`, the main file alone does not say what the
    // database holds.
    let has_frames = has_bytes(&companion(db, "-wal"));
    let header = match read_header(db) {
        Ok(header) => header,
        Err(error) => return error.kind() == ErrorKind::UnexpectedEof && !has_frames,
    };
    if !header.starts_with(HEADER_MAGIC) && !has_frames {
        return true;
    }
    let query = if has_frames {
        // Without `-shm`, SQLite would have to create it.
        if !companion(db, "-shm").exists() {
            return false;
        }
        // Takes part in locking, and maps the `-shm` without writing it.
        "?mode=ro&readonly_shm=1"
    } else if has_bytes(&companion(db, "-journal")) {
        // An unfinished write in rollback mode: the file alone is not the state.
        return false;
    } else {
        // Reads the file alone: takes no lock and creates no file.
        "?mode=ro&immutable=1"
    };
    let Ok(uri) = sqlite_file_uri(db) else {
        return false;
    };
    match quick_check(&format!("{uri}{query}")) {
        Ok(sound) => !sound,
        // Busy, locked and cannot-open prove nothing.
        Err(error) => matches!(
            error.sqlite_error_code(),
            Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt)
        ),
    }
}

/// `PRAGMA quick_check`, stopped at the first fault. It reads the whole file,
/// which only happens after a failure that names damage.
fn quick_check(uri: &str) -> rusqlite::Result<bool> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(uri, flags)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    let first: String = conn.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    Ok(first == "ok")
}

/// A `file:` URI for `path`, so that open parameters can be added.
pub(crate) fn sqlite_file_uri(path: &Path) -> Result<String> {
    use std::fmt::Write as _;
    let text = path
        .to_str()
        .ok_or_else(|| miette!("Database path {} is not valid UTF-8", path.display()))?;
    let text = text.strip_prefix(r"\\?\").unwrap_or(text);
    let mut uri = String::from(if text.starts_with('/') {
        "file://"
    } else {
        "file:///"
    });
    for byte in text.bytes() {
        match byte {
            b'\\' | b'/' => uri.push('/'),
            b if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b':') => {
                uri.push(char::from(b))
            }
            b => write!(&mut uri, "%{b:02X}").into_diagnostic()?,
        }
    }
    Ok(uri)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A closed database in WAL mode: the file alone, with a table of many pages.
    fn database(dir: &Path) -> PathBuf {
        let db = dir.join("ledger.db");
        let conn = Connection::open(&db).expect("open");
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; CREATE TABLE t(x);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 200)
             INSERT INTO t SELECT hex(zeroblob(250)) FROM n;",
        )
        .expect("fill");
        drop(conn);
        db
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    /// The verdict, after proof that reaching it wrote and created nothing.
    fn verdict(db: &Path) -> bool {
        let dir = db.parent().expect("parent");
        let before = (names(dir), std::fs::read(db).ok());
        let damaged = is_damaged(db);
        assert_eq!((names(dir), std::fs::read(db).ok()), before);
        damaged
    }

    #[test]
    fn a_sound_missing_or_empty_database_is_not_damaged() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = tmp.path().join("ledger.db");
        assert!(!verdict(&db));
        std::fs::write(&db, b"").expect("empty");
        assert!(!verdict(&db));
        std::fs::remove_file(&db).expect("remove");
        assert!(!verdict(&database(tmp.path())));
    }

    #[rstest::rstest]
    #[case::zeros(|good: &[u8]| vec![0; good.len()])]
    #[case::other_bytes(|_: &[u8]| b"not a database".to_vec())]
    #[case::cut_short(|good: &[u8]| good[..good.len() / 2].to_vec())]
    #[case::zeros_after_the_first_page(|good: &[u8]| {
        let mut bytes = good.to_vec();
        bytes[4096..].fill(0);
        bytes
    })]
    fn a_damaged_file_is_found(#[case] damage: fn(&[u8]) -> Vec<u8>) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = database(tmp.path());
        let good = std::fs::read(&db).expect("read");
        std::fs::write(&db, damage(&good)).expect("damage");
        assert!(verdict(&db));
    }

    #[rstest::rstest]
    #[case::rollback_lock("PRAGMA journal_mode = DELETE; BEGIN EXCLUSIVE;")]
    #[case::wal_write_lock("BEGIN EXCLUSIVE; INSERT INTO t VALUES ('a');")]
    #[case::wal_held_alone("PRAGMA locking_mode = EXCLUSIVE; INSERT INTO t VALUES ('a');")]
    fn a_locked_database_is_not_damaged(#[case] hold: &str) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = database(tmp.path());
        let holder = Connection::open(&db).expect("holder");
        holder.execute_batch(hold).expect("hold");
        assert!(!is_damaged(&db));
    }

    #[test]
    fn a_database_in_use_is_read_through_its_wal() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = database(tmp.path());
        let holder = Connection::open(&db).expect("holder");
        holder
            .execute_batch("INSERT INTO t VALUES ('a');")
            .expect("write");
        assert!(has_bytes(&companion(&db, "-wal")));
        let wal = std::fs::read(companion(&db, "-wal")).expect("wal");
        assert!(!verdict(&db));
        assert_eq!(std::fs::read(companion(&db, "-wal")).expect("wal"), wal);
    }

    #[test]
    fn the_backup_is_named_only_when_one_that_reads_lies_there() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = database(tmp.path());
        std::fs::write(tmp.path().join("ledger.db.2.bak"), [0; 200]).expect("blank backup");
        assert_eq!(newest_backup(&db), None);
        let none = help_text(&db, None);
        assert!(!none.contains("backup"), "{none}");

        let backup = tmp.path().join("ledger.db.1.bak");
        std::fs::copy(&db, &backup).expect("backup");
        assert_eq!(newest_backup(&db), Some(backup.clone()));
        let some = help_text(&db, Some(&backup));
        assert!(some.contains(&backup.display().to_string()), "{some}");
        assert!(!some.contains('\n') && !none.contains('\n'));
    }

    #[test]
    fn an_error_that_names_no_damage_gets_no_advice() {
        assert_eq!(damaged_database_help(&miette!("database is locked")), None);
    }
}
