use super::capture_budget::CapturePhase;
use super::passive_db::read_architecture_in_phase;
use crate::state::layout::Layout;
use rusqlite::{Connection, OpenFlags};
use std::{
    cell::Cell,
    collections::BTreeSet,
    fs,
    os::windows::fs::FileExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(crate) struct QuietFixture {
    pub(crate) _dir: tempfile::TempDir,
    pub(crate) layout: Layout,
    pub(crate) premise: Vec<String>,
    pub(crate) nonce: String,
}

impl QuietFixture {
    pub(crate) fn state(&self) -> PathBuf {
        self.layout.state_subdir().as_std_path().to_path_buf()
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.state().join(name)
    }
}

pub(crate) const DB: &str = "ledger.db";
pub(crate) const WAL: &str = "ledger.db-wal";
pub(crate) const SHM: &str = "ledger.db-shm";
pub(crate) const JOURNAL: &str = "ledger.db-journal";
pub(crate) const MARKER: &str = "quiet-fixture-0707.marker";

pub(crate) fn marker_ok(dir: &Path, nonce: &str) -> bool {
    fs::read_to_string(dir.join(MARKER)).ok().as_deref() == Some(nonce)
}

pub(crate) fn quiet_fixture() -> QuietFixture {
    let dir = tempfile::tempdir().unwrap();
    let canonical = dunce::canonicalize(dir.path()).unwrap();
    let root = camino::Utf8Path::from_path(&canonical).unwrap();
    let layout = Layout::new(root);
    fs::create_dir_all(layout.state_subdir()).unwrap();
    let nonce = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let state = layout.state_subdir();
    fs::write(state.join(MARKER), &nonce).unwrap();
    let connection = Connection::open(state.join(DB)).unwrap();
    connection
        .execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE observed(value INTEGER NOT NULL);
             INSERT INTO observed VALUES (1); PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .unwrap();
    connection.close().unwrap();
    let reader =
        Connection::open_with_flags(state.join(DB), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let _value: i64 = reader
        .query_row("SELECT value FROM observed", [], |row| row.get(0))
        .unwrap();
    reader.close().unwrap();
    let mut premise = Vec::new();
    match fs::metadata(state.join(WAL)) {
        Ok(metadata) if metadata.len() == 0 => {}
        Ok(metadata) => premise.push(format!("wal_len={}", metadata.len())),
        Err(error) => premise.push(format!("wal_missing={error}")),
    }
    match fs::metadata(state.join(SHM)) {
        Ok(metadata) if metadata.len() > 0 && metadata.len() % 32_768 == 0 => {}
        Ok(metadata) => premise.push(format!("shm_len={}", metadata.len())),
        Err(error) => premise.push(format!("shm_missing={error}")),
    }
    if state.join(JOURNAL).exists() {
        premise.push("journal_present".to_string());
    }
    QuietFixture {
        _dir: dir,
        layout,
        premise,
        nonce,
    }
}

pub(crate) fn observe(
    layout: &Layout,
    phase: CapturePhase<'_>,
    verified: bool,
) -> (Option<(i64, i64)>, bool) {
    let ran = Cell::new(false);
    let seen = read_architecture_in_phase(layout, verified, phase, |connection, _deadline| {
        ran.set(true);
        let value: i64 = connection
            .query_row("SELECT value FROM observed", [], |row| row.get(0))
            .unwrap_or(-1);
        let temp: i64 = connection
            .query_row("PRAGMA temp_store", [], |row| row.get(0))
            .unwrap_or(-1);
        (connection, (value, temp))
    });
    (seen, ran.get())
}

pub(crate) type Stamp = (String, u64, Option<SystemTime>);

pub(crate) fn stamps(state: &Path) -> Vec<Stamp> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(state).unwrap() {
        let entry = entry.unwrap();
        let metadata = entry.metadata().unwrap();
        entries.push((
            entry.file_name().to_string_lossy().into_owned(),
            metadata.len(),
            metadata.modified().ok(),
        ));
    }
    entries.sort();
    entries
}

pub(crate) fn patch(path: &Path, offset: u64, bytes: &[u8]) {
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    let written = file.seek_write(bytes, offset).unwrap();
    assert_eq!(written, bytes.len());
}

pub(crate) fn sql_attempt(path: &Path) -> String {
    let fail = |stage: &str, error: rusqlite::Error| -> String {
        match error {
            rusqlite::Error::SqliteFailure(failure, _) => {
                format!(
                    "stage={stage} code={:?} ext={}",
                    failure.code, failure.extended_code
                )
            }
            other => format!("stage={stage} other={other}"),
        }
    };
    let connection = match Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(connection) => connection,
        Err(error) => return fail("open", error),
    };
    connection.busy_timeout(Duration::ZERO).unwrap();
    if let Err(error) = connection.execute_batch("BEGIN IMMEDIATE") {
        return fail("begin", error);
    }
    if let Err(error) = connection.execute("INSERT INTO observed VALUES (2)", []) {
        return fail("insert", error);
    }
    if let Err(error) = connection.execute_batch("COMMIT") {
        return fail("commit", error);
    }
    drop(connection);
    "stage=none".to_string()
}

fn codes_string(
    state: &Path,
    mut action: impl FnMut(&Path, &str) -> std::io::Result<()>,
) -> String {
    let mut parts = Vec::new();
    for (label, name) in [("main", DB), ("wal", WAL), ("shm", SHM)] {
        let code = match action(&state.join(name), name) {
            Ok(()) => "ok".to_string(),
            Err(error) => match error.raw_os_error() {
                Some(code) => code.to_string(),
                None => format!("{error}"),
            },
        };
        parts.push(format!("{label}={code}"));
    }
    parts.join(" ")
}

pub(crate) fn write_open_codes(state: &Path) -> String {
    codes_string(state, |path, _| {
        fs::OpenOptions::new().write(true).open(path).map(|_| ())
    })
}

pub(crate) fn rename_codes(state: &Path) -> String {
    codes_string(state, |path, name| {
        fs::rename(path, path.with_file_name(format!("{name}.moved")))
    })
}

pub(crate) fn remove_codes(state: &Path) -> String {
    codes_string(state, |path, _| fs::remove_file(path))
}

pub(crate) struct PairWatcher {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<BTreeSet<Vec<Stamp>>>>,
}

impl PairWatcher {
    pub(crate) fn start(state: PathBuf) -> PairWatcher {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let (send, receive) = mpsc::channel::<()>();
        let handle = thread::spawn(move || {
            let mut samples = BTreeSet::new();
            samples.insert(stamps(&state));
            let _ = send.send(());
            while !thread_stop.load(Ordering::Relaxed) {
                samples.insert(stamps(&state));
                thread::sleep(Duration::from_millis(5));
            }
            samples
        });
        receive.recv_timeout(Duration::from_secs(10)).unwrap();
        PairWatcher {
            stop,
            handle: Some(handle),
        }
    }

    pub(crate) fn finish(self) -> BTreeSet<Vec<Stamp>> {
        let mut this = self;
        this.stop.store(true, Ordering::Release);
        let handle = this.handle.take().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !handle.is_finished() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(handle.is_finished(), "pair watcher thread did not stop");
        handle.join().unwrap()
    }
}

impl Drop for PairWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !handle.is_finished() && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

pub(crate) struct MappingGuard {
    view: windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
}

pub(crate) fn hold_writable_mapping(path: &Path) -> MappingGuard {
    use std::{os::windows::io::AsRawHandle, ptr};
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            PAGE_READWRITE,
        },
    };

    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    // SAFETY: the open file handle stays live through the mapping calls, and the
    // mapping handle is closed after the view is created. The view is unmapped
    // once in MappingGuard::drop.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let view: MEMORY_MAPPED_VIEW_ADDRESS = unsafe {
        let mapping = CreateFileMappingW(
            file.as_raw_handle(),
            ptr::null(),
            PAGE_READWRITE,
            0,
            0,
            ptr::null(),
        );
        assert!(!mapping.is_null());
        let view = MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, 0);
        assert_ne!(CloseHandle(mapping), 0);
        view
    };
    assert!(!view.Value.is_null());
    drop(file);
    MappingGuard { view }
}

impl Drop for MappingGuard {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::UnmapViewOfFile;
        // SAFETY: the view was returned by MapViewOfFile and is unmapped once.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let _ = unsafe { UnmapViewOfFile(self.view) };
    }
}
