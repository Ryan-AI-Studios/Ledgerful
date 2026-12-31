//! What to say when the project's `ledger.db` or its graph store `ledger.cozo`
//! is damaged (0851). Both are SQLite files.
//!
//! An error text that names damage is only a reason to look. The advice is
//! given only when the file itself fails a check that writes nothing to the
//! database and creates no file beside it. Nothing is repaired here.

use crate::state::StateError;
use crate::state::layout::get_layout_or_cwd_if_not_git;
use crate::state::migrations::get_migrations_count;
use miette::{Diagnostic, IntoDiagnostic, Result, miette};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use rusqlite_migration::MigrationDefinitionError;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The two texts by which SQLite reports a damaged file.
const DAMAGE_TEXTS: [&str; 2] = ["file is not a database", "database disk image is malformed"];
/// Every SQLite 3 database starts with these bytes.
const HEADER_MAGIC: &[u8] = b"SQLite format 3\0";
/// A database that stays locked this long is left unjudged.
const BUSY_TIMEOUT: Duration = Duration::from_millis(200);

/// The tables that hold the recorded work. A write open leaves all of them.
const LEDGER_TABLES: [&str; 6] = [
    "transactions",
    "ledger_entries",
    "token_provenance",
    "transaction_links",
    "tx_tombstones",
    "ledger_recovery_manifest",
];

/// What the check of one file showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Health {
    Sound,
    Damaged,
    /// Missing, empty, not a file, locked, being written, or not to be read
    /// without writing.
    Unjudged,
}

/// The `help:` text for a failed command, when its error names damage and one of
/// the project's own databases really is damaged: `ledger.db` first, and the
/// graph store only when `ledger.db` is sound. Any other error costs a look at
/// its text and nothing else.
pub fn damaged_database_help(error: &miette::Report) -> Option<String> {
    advice(&state_of_damage(error)?)
}

/// [`damaged_database_help`] for the state folder that the caller already has.
pub(crate) fn damaged_database_help_in(error: &miette::Report, state: &Path) -> Option<String> {
    names_damage(error).then(|| advice(state)).flatten()
}

/// How much of a ledger table is read to judge it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    /// Its first row: cheap enough for every answer. It finds a missing table
    /// and damage at its beginning.
    FirstRow,
    /// All its pages and those of its indexes.
    Whole,
}

/// The first ledger table of an open database that is missing or cannot be
/// read, and the advice for it (0871). Damage elsewhere in the file is not
/// found here.
pub(crate) fn unreadable_ledger_table(
    conn: &Connection,
    state: &Path,
    look: Look,
) -> Option<(&'static str, String)> {
    let table = LEDGER_TABLES
        .into_iter()
        .find(|table| table_fails(conn, table, look))?;
    let db = absolute(&state.join("ledger.db"));
    Some((table, help_text(&db, newest_backup(&db).as_deref())))
}

/// The advice of [`unreadable_ledger_table`] as a command gives it. Where a
/// newer Ledgerful upgraded the database, that is said in its place: the newer
/// release may have removed or moved the table (0876).
pub(crate) fn ledger_table_advice(conn: &Connection, state: &Path, look: Look) -> Option<String> {
    let (_, damage) = unreadable_ledger_table(conn, state, look)?;
    Some(newer_database_text(conn).unwrap_or(damage))
}

/// The message and help of [`StateError::SchemaTooNew`], for a database that
/// still opens read-only.
fn newer_database_text(conn: &Connection) -> Option<String> {
    let found: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .ok()?;
    let found = usize::try_from(found).ok()?;
    let supported = get_migrations_count();
    if found <= supported {
        return None;
    }
    let error = StateError::SchemaTooNew {
        found,
        supported,
        source: rusqlite_migration::Error::MigrationDefinition(
            MigrationDefinitionError::DatabaseTooFarAhead,
        ),
    };
    let text = match error.help() {
        Some(help) => format!("{error} {help}"),
        None => error.to_string(),
    };
    Some(text)
}

/// Missing, or damaged. A busy or locked database proves neither.
fn table_fails(conn: &Connection, table: &str, look: Look) -> bool {
    let checked = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [table],
            |row| row.get::<_, bool>(0),
        )
        .and_then(|present| {
            if !present {
                return Ok(false);
            }
            // `table` is one of the fixed names above.
            if look == Look::FirstRow {
                let first = format!("SELECT * FROM {table} NOT INDEXED LIMIT 1");
                return match conn.query_row(&first, [], |_| Ok(())) {
                    Ok(()) | Err(rusqlite::Error::QueryReturnedNoRows) => Ok(true),
                    Err(error) => Err(error),
                };
            }
            conn.query_row(&format!("PRAGMA quick_check({table})"), [], |row| {
                row.get::<_, String>(0)
            })
            .map(|first| first == "ok")
        });
    match checked {
        Ok(sound) => !sound,
        Err(error) => matches!(
            error.sqlite_error_code(),
            Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt)
        ),
    }
}

/// What the files in the state folder call for.
fn advice(state: &Path) -> Option<String> {
    let db = state.join("ledger.db");
    match health(&db) {
        Health::Damaged => {
            let db = absolute(&db);
            Some(help_text(&db, newest_backup(&db).as_deref()))
        }
        Health::Sound => {
            let graph = state.join("ledger.cozo");
            // The files that belong to a linked store lie elsewhere.
            (!graph.is_symlink() && health(&graph) == Health::Damaged)
                .then(|| graph_help_text(&absolute(&graph)))
        }
        Health::Unjudged => None,
    }
}

/// The project's state folder, looked up only for an error that names damage.
fn state_of_damage(error: &miette::Report) -> Option<PathBuf> {
    if !names_damage(error) {
        return None;
    }
    let layout = get_layout_or_cwd_if_not_git().ok()?;
    Some(layout.state_subdir().into_std_path_buf())
}

fn names_damage(error: &miette::Report) -> bool {
    error.chain().any(|cause| {
        let text = cause.to_string();
        DAMAGE_TEXTS.iter().any(|damage| text.contains(damage))
    })
}

/// Absolute, and with the separators of this system.
fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The graph store holds no transactions, but not all of it can be built again
/// (see the refusal text in `state::cozo::init`).
fn graph_help_text(graph: &Path) -> String {
    format!(
        "The graph store is damaged: \"{}\". Move the files whose names start with ledger.cozo \
         out of that folder and keep them. Then run `ledgerful index --analyze-graph`, and \
         `ledgerful index --semantic` if you used semantic search. Some things do not come back, \
         such as graph nodes added by `ledger commit` and imported advisory data. \
         Your recorded transactions are in ledger.db and are not affected.",
        graph.display()
    )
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

/// `Damaged` only when the file is shown to be damaged.
fn health(db: &Path) -> Health {
    unless_changed(db, || examine(db))
}

/// The check of a file that is read alone takes no lock, so a writer that
/// starts meanwhile can make a sound database look damaged. Such a verdict
/// holds only when nothing was written during the check.
fn unless_changed(db: &Path, check: impl FnOnce() -> Health) -> Health {
    let before = stamps(db);
    match check() {
        Health::Damaged if stamps(db) != before => Health::Unjudged,
        health => health,
    }
}

/// Size and time of the database and of the files that hold unfinished writes.
fn stamps(db: &Path) -> [Option<(u64, Option<SystemTime>)>; 3] {
    ["", "-wal", "-journal"].map(|suffix| {
        let meta = std::fs::metadata(companion(db, suffix)).ok()?;
        Some((meta.len(), meta.modified().ok()))
    })
}

fn examine(db: &Path) -> Health {
    let Ok(meta) = std::fs::metadata(db) else {
        return Health::Unjudged;
    };
    // An empty file is a new database to SQLite.
    if !meta.is_file() || meta.len() == 0 {
        return Health::Unjudged;
    }
    // With frames in the `-wal`, the main file alone does not say what the
    // database holds.
    let has_frames = has_bytes(&companion(db, "-wal"));
    let header = match read_header(db) {
        Ok(header) => header,
        Err(error) if error.kind() == ErrorKind::UnexpectedEof && !has_frames => {
            return Health::Damaged;
        }
        Err(_) => return Health::Unjudged,
    };
    if !header.starts_with(HEADER_MAGIC) && !has_frames {
        return Health::Damaged;
    }
    let query = if has_frames {
        // Without `-shm`, SQLite would have to create it.
        if !companion(db, "-shm").exists() {
            return Health::Unjudged;
        }
        // Takes part in locking, and maps the `-shm` without writing it.
        "?mode=ro&readonly_shm=1"
    } else if has_bytes(&companion(db, "-journal")) {
        // An unfinished write in rollback mode: the file alone is not the state.
        return Health::Unjudged;
    } else {
        // Reads the file alone: takes no lock and creates no file.
        "?mode=ro&immutable=1"
    };
    let Ok(uri) = sqlite_file_uri(db) else {
        return Health::Unjudged;
    };
    match quick_check(&format!("{uri}{query}")) {
        Ok(true) => Health::Sound,
        Ok(false) => Health::Damaged,
        Err(error) => match error.sqlite_error_code() {
            Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt) => Health::Damaged,
            // Busy, locked and cannot-open prove nothing.
            _ => Health::Unjudged,
        },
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
    fn verdict(db: &Path) -> Health {
        let dir = db.parent().expect("parent");
        let before = (names(dir), std::fs::read(db).ok());
        let health = health(db);
        assert_eq!((names(dir), std::fs::read(db).ok()), before);
        health
    }

    #[test]
    fn a_sound_missing_or_empty_database_is_not_damaged() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = tmp.path().join("ledger.db");
        assert_eq!(verdict(&db), Health::Unjudged);
        std::fs::write(&db, b"").expect("empty");
        assert_eq!(verdict(&db), Health::Unjudged);
        std::fs::remove_file(&db).expect("remove");
        assert_eq!(verdict(&database(tmp.path())), Health::Sound);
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
        assert_eq!(verdict(&db), Health::Damaged);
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
        assert_ne!(health(&db), Health::Damaged);
    }

    #[test]
    fn a_database_written_during_the_check_is_not_called_damaged() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = database(tmp.path());
        assert_eq!(unless_changed(&db, || Health::Damaged), Health::Damaged);

        let writer = Connection::open(&db).expect("writer");
        let while_writing = unless_changed(&db, || {
            writer
                .execute_batch("INSERT INTO t VALUES ('a');")
                .expect("write");
            Health::Damaged
        });
        assert_eq!(while_writing, Health::Unjudged);

        let while_checkpointing = unless_changed(&db, || {
            writer
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .expect("checkpoint");
            Health::Damaged
        });
        assert_eq!(while_checkpointing, Health::Unjudged);
    }

    #[test]
    fn a_blanked_wal_beside_a_sound_database_is_not_damage() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let live = database(tmp.path());
        let holder = Connection::open(&live).expect("holder");
        holder
            .execute_batch("INSERT INTO t VALUES ('a');")
            .expect("write");
        // The three files as a crash leaves them, with the `-wal` blanked.
        let crashed = tempfile::tempdir().expect("tempdir");
        let db = crashed.path().join("ledger.db");
        for suffix in ["", "-wal", "-shm"] {
            std::fs::copy(companion(&live, suffix), companion(&db, suffix)).expect("copy");
        }
        let wal = companion(&db, "-wal");
        let len = std::fs::read(&wal).expect("wal").len();
        std::fs::write(&wal, vec![0; len]).expect("blank");
        assert_eq!(verdict(&db), Health::Sound);
    }

    #[test]
    fn damage_named_by_another_file_gives_no_advice_on_sound_ones() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = database(tmp.path());
        let graph = tmp.path().join("ledger.cozo");
        std::fs::copy(&db, &graph).expect("graph");
        assert_eq!(advice(tmp.path()), None);
        std::fs::write(&graph, [0; 8192]).expect("damage");
        assert!(advice(tmp.path()).is_some_and(|text| text.contains("graph store")));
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
        assert_eq!(verdict(&db), Health::Sound);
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

    /// A database at the current schema, closed.
    fn ledger_database(dir: &Path) -> PathBuf {
        let db = dir.join("ledger.db");
        let mut conn = Connection::open(&db).expect("open");
        crate::state::migrations::get_migrations()
            .to_latest(&mut conn)
            .expect("migrate");
        drop(conn);
        db
    }

    /// Both looks, which agree on what these tests do.
    fn unreadable(dir: &Path) -> Option<(&'static str, String)> {
        let conn = Connection::open(dir.join("ledger.db")).expect("open");
        let whole = unreadable_ledger_table(&conn, dir, Look::Whole);
        assert_eq!(unreadable_ledger_table(&conn, dir, Look::FirstRow), whole);
        whole
    }

    #[test]
    fn a_missing_ledger_table_is_found_and_a_sound_schema_is_not() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = ledger_database(tmp.path());
        assert_eq!(unreadable(tmp.path()), None);

        Connection::open(&db)
            .expect("open")
            .execute_batch("DROP TABLE ledger_recovery_manifest;")
            .expect("drop");
        let (table, advice) = unreadable(tmp.path()).expect("a finding");
        assert_eq!(table, "ledger_recovery_manifest");
        assert!(advice.contains("database is damaged"), "{advice}");
    }

    #[test]
    fn a_newer_database_with_a_missing_table_is_not_called_damaged() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = ledger_database(tmp.path());
        let conn = Connection::open(&db).expect("open");
        let advice = || ledger_table_advice(&conn, tmp.path(), Look::Whole);
        let newer = crate::state::migrations::get_migrations_count() + 1;
        let raise = || {
            conn.pragma_update(None, "user_version", newer as i64)
                .expect("raise version");
        };

        conn.execute_batch("DROP TABLE ledger_recovery_manifest;")
            .expect("drop");
        let damaged = advice().expect("advice");
        assert!(damaged.contains("database is damaged"), "{damaged}");

        raise();
        let text = advice().expect("advice");
        assert!(text.contains("upgraded by a newer Ledgerful"), "{text}");
        assert!(text.contains("Update this Ledgerful"), "{text}");
        assert!(!text.contains("damaged"), "{text}");

        // With every table there, there is nothing to say.
        let sound = tempfile::tempdir().expect("tempdir");
        let conn = Connection::open(ledger_database(sound.path())).expect("open");
        conn.pragma_update(None, "user_version", newer as i64)
            .expect("raise version");
        assert_eq!(ledger_table_advice(&conn, sound.path(), Look::Whole), None);
    }

    #[test]
    fn a_ledger_table_with_a_blanked_page_is_found() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = ledger_database(tmp.path());
        let (page, size): (usize, usize) = {
            let conn = Connection::open(&db).expect("open");
            let page = conn
                .query_row(
                    "SELECT rootpage FROM sqlite_master WHERE name = 'transactions'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .expect("root page");
            let size = conn
                .query_row("PRAGMA page_size", [], |row| row.get::<_, i64>(0))
                .expect("page size");
            (page as usize, size as usize)
        };
        let mut bytes = std::fs::read(&db).expect("read");
        bytes[(page - 1) * size..page * size].fill(0);
        std::fs::write(&db, bytes).expect("damage");
        assert_eq!(
            unreadable(tmp.path()).map(|(table, _)| table),
            Some("transactions")
        );
    }

    #[test]
    fn an_error_that_names_no_damage_gets_no_advice() {
        assert_eq!(damaged_database_help(&miette!("database is locked")), None);
    }
}
