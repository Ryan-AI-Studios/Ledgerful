//! 0628: test-only seam for the Cozo schema migration and its open guard.
//!
//! A thread-local, fallible hook fired at named points. Production builds do
//! not compile this module (`#[cfg(test)]` in `mod.rs`), and the seam adds no
//! behaviour: with no hook installed, `fire` returns `Ok(())`.
//!
//! **A hook must never call the store being migrated.** The migration's write
//! transaction holds the instance's write lock, so a same-instance call from a
//! hook would block forever. A hook may block on a channel (sequencing), return
//! an error (fault injection) or open a *different* handle.

use std::cell::RefCell;

/// The observable points of an open and of a migration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Point {
    /// After the plain schema-version read of `migrate_cozo_schema`.
    VersionRead(u32),
    /// After the node rows were rewritten.
    AfterNodes,
    /// After the edge rows were rewritten, before the version put.
    AfterEdges,
    /// The open guard found the lock held (first attempt only).
    GuardContended,
    /// The open guard took the lock.
    GuardHeld,
    /// The version read inside the migration transaction.
    TxVersionRead(u32),
    /// The version put is done; the commit is next.
    BeforeCommit,
    /// The path `initialize_instance` hands to the backend.
    BackendOpen(std::path::PathBuf),
    /// The migration transaction's worker thread was joined.
    WorkerJoined,
    /// The open guard is about to unlock.
    GuardReleased,
    /// `CozoStorage::new_with_options` resolved the store path; the guard is next.
    StoreResolved,
}

type Hook = Box<dyn FnMut(Point) -> miette::Result<()>>;

thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

/// Run the installed hook, if any. The hook is taken out while it runs and put
/// back afterwards, so a hook that panics leaves the slot empty.
pub(crate) fn fire(point: Point) -> miette::Result<()> {
    let taken = HOOK.with(|slot| slot.borrow_mut().take());
    let Some(mut hook) = taken else {
        return Ok(());
    };
    let result = hook(point);
    HOOK.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = Some(hook);
        }
    });
    result
}

/// Clears this thread's hook when dropped.
pub(super) struct Installed {
    _private: (),
}

impl Drop for Installed {
    fn drop(&mut self) {
        HOOK.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}

/// Install `hook` for the current thread until the returned guard drops.
pub(super) fn install(hook: impl FnMut(Point) -> miette::Result<()> + 'static) -> Installed {
    HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(hook));
    });
    Installed { _private: () }
}

/// Runs on the write-transaction worker after its transaction ended, before the
/// worker drops its clone of the instance: a test can hold the worker there.
pub(crate) type WorkerExitGate = Box<dyn FnOnce() + Send>;

thread_local! {
    static WORKER_EXIT_GATE: RefCell<Option<WorkerExitGate>> = const { RefCell::new(None) };
    static WORKER_EXIT_BUDGET: std::cell::Cell<Option<std::time::Duration>> =
        const { std::cell::Cell::new(None) };
}

/// The next write transaction begun on this thread runs `gate` on its worker.
pub(crate) fn set_worker_exit_gate(gate: WorkerExitGate) {
    WORKER_EXIT_GATE.with(|slot| *slot.borrow_mut() = Some(gate));
}

pub(crate) fn take_worker_exit_gate() -> Option<WorkerExitGate> {
    WORKER_EXIT_GATE.with(|slot| slot.borrow_mut().take())
}

/// Overrides the worker exit budget on this thread (`None` restores it).
pub(crate) fn set_worker_exit_budget(budget: Option<std::time::Duration>) {
    WORKER_EXIT_BUDGET.with(|slot| slot.set(budget));
}

pub(crate) fn worker_exit_budget_override() -> Option<std::time::Duration> {
    WORKER_EXIT_BUDGET.with(|slot| slot.get())
}
