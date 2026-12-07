//! Windows retry for tantivy's atomic `meta.json` replace (0626).
//!
//! `IndexWriter::commit` saves `meta.json` (and `.managed.json`) through
//! `Directory::atomic_write`, which on `MmapDirectory` writes a temp file and
//! renames it over the target with `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`.
//! On Windows that rename fails with `ERROR_ACCESS_DENIED` (5) while any other
//! handle is open on the target, even one that shares delete access: another
//! `ledgerful` reading the index, a reader's meta-file watcher, or a virus
//! scanner. One `atomic_write` is idempotent (a failed persist deletes its temp
//! file), so only that call is retried, briefly, and never the whole commit.
//!
//! [`RetryingDirectory`] forwards every [`Directory`] method to the wrapped
//! [`MmapDirectory`], including the two that have trait defaults
//! (`open_read`, and `acquire_lock`, whose default would replace the mmap
//! directory's file lock) and `watch` (without it a reader loses its watcher).
//! Only `atomic_write` differs. The engine uses it on Windows only.

use std::fmt;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tantivy::directory::error::{DeleteError, LockError, OpenReadError, OpenWriteError};
use tantivy::directory::{
    Directory, DirectoryLock, FileHandle, FileSlice, Lock, MmapDirectory, WatchCallback,
    WatchHandle, WritePtr,
};

/// Win32 `ERROR_ACCESS_DENIED`: the replace-rename hit an open handle.
pub(crate) const ERROR_ACCESS_DENIED: i32 = 5;
/// Win32 `ERROR_SHARING_VIOLATION`: the target is open without the needed sharing.
pub(crate) const ERROR_SHARING_VIOLATION: i32 = 32;

/// Sleeps between attempts: up to 7 attempts and 630 ms of scheduled backoff.
/// The cap is a fixed policy, not derived from how long a commit takes; the
/// last error is returned unchanged when it is exhausted.
pub(crate) const RETRY_BACKOFF_MS: [u64; 6] = [10, 20, 40, 80, 160, 320];

/// Called before each retry with the 1-based number of the attempt that failed,
/// its error, and the delay to wait. Production sleeps; tests observe.
pub(crate) type RetryHook = Arc<dyn Fn(usize, &io::Error, Duration) + Send + Sync>;

/// True for the two transient Windows rename failures, and never on another OS
/// (there `5` is `EIO`, which must not be retried).
pub(crate) fn windows_retryable(error: &io::Error) -> bool {
    cfg!(windows)
        && matches!(
            error.raw_os_error(),
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
        )
}

/// Run `op`, retrying a `retryable` error after each delay in
/// [`RETRY_BACKOFF_MS`]. Stops at the first success, returns a non-retryable
/// error at once, and returns the last error unchanged when the delays run out.
pub(crate) fn retry_io<T>(
    mut op: impl FnMut() -> io::Result<T>,
    retryable: impl Fn(&io::Error) -> bool,
    before_retry: &dyn Fn(usize, &io::Error, Duration),
) -> io::Result<T> {
    let mut attempt = 1;
    loop {
        let error = match op() {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let Some(&delay_ms) = RETRY_BACKOFF_MS.get(attempt - 1) else {
            return Err(error);
        };
        if !retryable(&error) {
            return Err(error);
        }
        before_retry(attempt, &error, Duration::from_millis(delay_ms));
        attempt += 1;
    }
}

/// An [`MmapDirectory`] whose `atomic_write` retries transient Windows rename
/// failures; every other method is forwarded unchanged.
#[derive(Clone)]
pub(crate) struct RetryingDirectory {
    inner: MmapDirectory,
    before_retry: RetryHook,
}

impl RetryingDirectory {
    pub(crate) fn new(inner: MmapDirectory) -> Self {
        Self {
            inner,
            before_retry: Arc::new(|_, _, delay| std::thread::sleep(delay)),
        }
    }

    /// Test seam: observe each retry (and act on it) instead of sleeping.
    #[cfg(all(test, windows))]
    pub(crate) fn with_hook(inner: MmapDirectory, before_retry: RetryHook) -> Self {
        Self {
            inner,
            before_retry,
        }
    }
}

impl fmt::Debug for RetryingDirectory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RetryingDirectory")
            .field(&self.inner)
            .finish()
    }
}

impl Directory for RetryingDirectory {
    fn get_file_handle(&self, path: &Path) -> Result<Arc<dyn FileHandle>, OpenReadError> {
        self.inner.get_file_handle(path)
    }

    fn open_read(&self, path: &Path) -> Result<FileSlice, OpenReadError> {
        self.inner.open_read(path)
    }

    fn delete(&self, path: &Path) -> Result<(), DeleteError> {
        self.inner.delete(path)
    }

    fn exists(&self, path: &Path) -> Result<bool, OpenReadError> {
        self.inner.exists(path)
    }

    fn open_write(&self, path: &Path) -> Result<WritePtr, OpenWriteError> {
        self.inner.open_write(path)
    }

    fn atomic_read(&self, path: &Path) -> Result<Vec<u8>, OpenReadError> {
        self.inner.atomic_read(path)
    }

    fn atomic_write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        retry_io(
            || self.inner.atomic_write(path, data),
            windows_retryable,
            &*self.before_retry,
        )
    }

    fn sync_directory(&self) -> io::Result<()> {
        self.inner.sync_directory()
    }

    fn acquire_lock(&self, lock: &Lock) -> Result<DirectoryLock, LockError> {
        self.inner.acquire_lock(lock)
    }

    fn watch(&self, watch_callback: WatchCallback) -> tantivy::Result<WatchHandle> {
        self.inner.watch(watch_callback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// A recognisable error: kind, text and a raw code that is not retryable
    /// on its own, so "the same error back" is checkable.
    fn marked(code: i32) -> io::Error {
        io::Error::from_raw_os_error(code)
    }

    fn always(_: &io::Error) -> bool {
        true
    }

    fn never(_: &io::Error) -> bool {
        false
    }

    #[test]
    fn retry_io_calls_once_when_the_first_attempt_succeeds() {
        let calls = Cell::new(0);
        let sleeps = RefCell::new(Vec::new());
        let result = retry_io(
            || {
                calls.set(calls.get() + 1);
                Ok(7)
            },
            always,
            &|_, _, delay| sleeps.borrow_mut().push(delay),
        );
        assert_eq!(result.unwrap(), 7);
        assert_eq!(calls.get(), 1);
        assert!(sleeps.borrow().is_empty());
    }

    #[test]
    fn retry_io_returns_the_last_error_unchanged_after_the_cap() {
        let calls = Cell::new(0);
        let seen = RefCell::new(Vec::new());
        let result: io::Result<()> = retry_io(
            || {
                calls.set(calls.get() + 1);
                Err(marked(4242))
            },
            always,
            &|attempt, error, delay| {
                seen.borrow_mut()
                    .push((attempt, error.raw_os_error(), delay))
            },
        );
        let error = result.unwrap_err();
        let expected = marked(4242);
        assert_eq!(error.raw_os_error(), Some(4242));
        assert_eq!(error.kind(), expected.kind());
        assert_eq!(error.to_string(), expected.to_string());
        assert_eq!(calls.get(), RETRY_BACKOFF_MS.len() + 1, "7 attempts");
        let seen = seen.into_inner();
        let attempts: Vec<usize> = seen.iter().map(|(attempt, _, _)| *attempt).collect();
        assert_eq!(attempts, (1..=RETRY_BACKOFF_MS.len()).collect::<Vec<_>>());
        let delays: Vec<Duration> = seen.iter().map(|(_, _, delay)| *delay).collect();
        let expected_delays: Vec<Duration> = RETRY_BACKOFF_MS
            .iter()
            .map(|ms| Duration::from_millis(*ms))
            .collect();
        assert_eq!(delays, expected_delays);
        assert_eq!(
            RETRY_BACKOFF_MS.iter().sum::<u64>(),
            630,
            "scheduled backoff cap"
        );
    }

    #[test]
    fn retry_io_returns_a_non_retryable_error_after_one_call() {
        let calls = Cell::new(0);
        let sleeps = Cell::new(0);
        let result: io::Result<()> = retry_io(
            || {
                calls.set(calls.get() + 1);
                Err(marked(2))
            },
            never,
            &|_, _, _| sleeps.set(sleeps.get() + 1),
        );
        assert_eq!(result.unwrap_err().raw_os_error(), Some(2));
        assert_eq!(calls.get(), 1);
        assert_eq!(sleeps.get(), 0);
    }

    #[test]
    fn retry_io_stops_at_the_first_success() {
        for k in 2..=RETRY_BACKOFF_MS.len() + 1 {
            let calls = Cell::new(0);
            let delays = RefCell::new(Vec::new());
            let result = retry_io(
                || {
                    calls.set(calls.get() + 1);
                    if calls.get() < k {
                        Err(marked(4242))
                    } else {
                        Ok(calls.get())
                    }
                },
                always,
                &|_, _, delay| delays.borrow_mut().push(delay),
            );
            assert_eq!(result.unwrap(), k, "success on attempt {k}");
            assert_eq!(calls.get(), k);
            let expected: Vec<Duration> = RETRY_BACKOFF_MS[..k - 1]
                .iter()
                .map(|ms| Duration::from_millis(*ms))
                .collect();
            assert_eq!(*delays.borrow(), expected);
        }
    }

    #[test]
    fn windows_retryable_is_codes_5_and_32_on_windows_only() {
        assert_eq!(
            windows_retryable(&marked(ERROR_ACCESS_DENIED)),
            cfg!(windows)
        );
        assert_eq!(
            windows_retryable(&marked(ERROR_SHARING_VIOLATION)),
            cfg!(windows)
        );
        assert!(!windows_retryable(&marked(2)));
        assert!(!windows_retryable(&io::Error::other("no raw code")));
    }
}
