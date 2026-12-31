//! 0628: one cross-process guard around every writable Cozo store open.
//!
//! A writable open writes before any migration code runs (the backend open,
//! `setup_schema`'s check-then-create, then `migrate_cozo_schema`), so the
//! guard is taken before `initialize_instance` and dropped when the open
//! returns; a live `CozoStorage` never holds it.
//!
//! The lock is an exclusive `fs4` lock (`flock` on Unix, `LockFileEx` on
//! Windows) on a sidecar file `<store file name>.open.lock` beside the store,
//! never on the store itself: `LockFileEx` is a mandatory range lock and would
//! block Cozo's own reads and writes. No opener deletes, renames or truncates
//! the sidecar, so two openers can never be split onto two files. Only an asked
//! for `reset --include-ledger` or `reset --all` removes it, with the store.
//!
//! **Scope.** The guarantee holds between `ledgerful` processes on one host
//! whose state directory is on a local filesystem that gives every participant
//! the same backing file and the same lock semantics. NFS, SMB/CIFS, WSL
//! `DrvFS`, container bind mounts and FUSE are unsupported and best-effort: a
//! lock can succeed there without excluding anyone else, and a Windows and a
//! WSL process opening one store do not necessarily exclude each other. Hard
//! links and bind mounts that give one file two unrelated paths are not
//! resolved to one identity. A lock error other than contention is returned,
//! never swallowed.

use miette::{Result, miette};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Interval between two attempts on a held lock.
pub(crate) const OPEN_GUARD_POLL: Duration = Duration::from_millis(50);
/// The contention-poll budget: time spent polling a held lock. It does not
/// bound opening the sidecar or any other filesystem call.
pub(crate) const OPEN_GUARD_BUDGET: Duration = Duration::from_secs(60);

/// Holds the exclusive lock on the sidecar until dropped.
#[derive(Debug)]
pub(crate) struct OpenGuard {
    file: File,
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        #[cfg(test)]
        let _ = super::migration_hooks::fire(super::migration_hooks::Point::GuardReleased);
        // The handle closes right after, which releases the lock in any case.
        let _ = fs4::fs_std::FileExt::unlock(&self.file);
    }
}

/// One identity per store on one OS: the canonical store path when the file
/// exists, else the canonical parent joined with the file name (an empty
/// parent is the current directory).
pub(crate) fn lock_identity(db_path: &Path) -> io::Result<PathBuf> {
    if db_path.exists() {
        return dunce::canonicalize(db_path);
    }
    let name = db_path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the store path has no file name",
        )
    })?;
    let parent = match db_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    Ok(dunce::canonicalize(parent)?.join(name))
}

/// The one path both the guard and the backend use for a store. An existing
/// store, or any alias of one, resolves to its canonical path; a missing store
/// to its canonical parent joined with its file name. A symbolic link at the
/// store path whose target cannot be resolved is refused before anything is
/// written: the backend would create the store through it, under a name the
/// guard of the target does not cover.
pub(crate) fn resolve_store_path(db_path: &Path) -> Result<PathBuf> {
    match std::fs::symlink_metadata(db_path) {
        Ok(meta) => dunce::canonicalize(db_path).map_err(|err| {
            if meta.file_type().is_symlink() {
                miette!(
                    "refusing to open the graph store through {}: it is a symbolic link whose \
                     target does not exist or cannot be resolved ({err}). Nothing was created. \
                     Point the link at an existing store, or remove it.",
                    db_path.display()
                )
            } else {
                miette!(
                    "cannot resolve the graph store path {}: {err}",
                    db_path.display()
                )
            }
        }),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            lock_identity(db_path).map_err(|err| {
                miette!(
                    "cannot resolve the graph store path {}: {err}",
                    db_path.display()
                )
            })
        }
        Err(err) => Err(miette!(
            "cannot inspect the graph store path {}: {err}",
            db_path.display()
        )),
    }
}

/// The sidecar beside the store: `<store file name>.open.lock`.
pub(crate) fn sidecar_path(identity: &Path) -> PathBuf {
    let mut name = identity
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".open.lock");
    identity.with_file_name(name)
}

/// A write-transaction worker that did not exit in time may still hold the
/// store, so the guard must outlive it: a keeper thread joins the workers and
/// only then drops the guard. If no thread can be started the guard is leaked
/// and the lock lasts until the process exits. It is never released early.
pub(crate) fn release_after_exit(guard: OpenGuard, workers: Vec<std::thread::JoinHandle<()>>) {
    let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(guard)));
    let held = std::sync::Arc::clone(&slot);
    let spawned = std::thread::Builder::new()
        .name("ledgerful-cozo-guard-keeper".to_string())
        .spawn(move || {
            for worker in workers {
                let _ = worker.join();
            }
            if let Ok(mut held) = held.lock() {
                drop(held.take());
            }
        });
    if spawned.is_err()
        && let Ok(mut slot) = slot.lock()
        && let Some(guard) = slot.take()
    {
        std::mem::forget(guard);
    }
}

/// The next sleep never overshoots the deadline.
pub(crate) fn next_sleep(remaining: Duration, poll: Duration) -> Duration {
    poll.min(remaining)
}

/// Take the guard for the store at `store`, polling a held lock every `poll`
/// for at most `budget`. `store` is the path `resolve_store_path` returned:
/// the sidecar is derived from it directly and the path is not resolved again,
/// so the guard and the backend can never pick two different files.
pub(crate) fn acquire(store: &Path, poll: Duration, budget: Duration) -> Result<OpenGuard> {
    let sidecar = sidecar_path(store);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&sidecar)
        .map_err(|err| {
            miette!(
                "cannot open the graph store guard {}: {err}",
                sidecar.display()
            )
        })?;
    let deadline = Instant::now() + budget;
    let mut contended = false;
    loop {
        let locked = fs4::fs_std::FileExt::try_lock_exclusive(&file).map_err(|err| {
            miette!(
                "cannot lock the graph store guard {}: {err}",
                sidecar.display()
            )
        })?;
        if locked {
            #[cfg(test)]
            super::migration_hooks::fire(super::migration_hooks::Point::GuardHeld)?;
            return Ok(OpenGuard { file });
        }
        if !contended {
            contended = true;
            #[cfg(test)]
            super::migration_hooks::fire(super::migration_hooks::Point::GuardContended)?;
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(miette!(
                "the graph store guard {} is still held after {budget:?} of polling: another \
                 ledgerful process may be opening, creating or upgrading this store. The \
                 {budget:?} cover only the polling. The store must be on a local filesystem. A \
                 very large graph can take longer than the polling window to upgrade; this \
                 command changed nothing, so re-run it once the other process has finished.",
                sidecar.display()
            ));
        }
        std::thread::sleep(next_sleep(deadline - now, poll));
    }
}
