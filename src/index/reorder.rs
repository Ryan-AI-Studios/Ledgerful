//! Bounded ordered reassembly for the parallel parse (0619).
//!
//! Workers take files in input order from a shared cursor ([`Admission`]) and
//! may finish in any order. The collector puts results back in input order
//! with a [`ReorderBuffer`], so a fresh full index assigns `project_files` and
//! `project_symbols` ids by input position rather than by completion order.
//!
//! Memory stays bounded. A worker may take a file that is not the oldest
//! undrained one (the "head") only while fewer than `files` slots are taken
//! but not yet drained and fewer than `bytes` estimated bytes are charged.
//! The head is always admitted, so one oversized file cannot deadlock the
//! pool. Every taken slot is delivered exactly once (see `SlotGuard` in
//! `worker_pool`), so the collector never waits on a result that cannot
//! arrive.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Condvar, Mutex, MutexGuard};

/// Most taken-but-undrained files (the head plus `MAX_REORDER_FILES - 1`).
pub(crate) const MAX_REORDER_FILES: u64 = 1024;
/// Admission stops taking non-head files once this many estimated bytes are
/// charged to taken-but-undrained slots.
pub(crate) const MAX_REORDER_BYTES: u64 = 64 * 1024 * 1024;
/// Fixed per-slot charge on top of file or payload size.
pub(crate) const PER_FILE_OVERHEAD_BYTES: u64 = 4096;

/// Reorder window bounds. Production always uses [`ReorderBounds::default`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReorderBounds {
    pub(crate) files: u64,
    pub(crate) bytes: u64,
}

impl Default for ReorderBounds {
    fn default() -> Self {
        Self {
            files: MAX_REORDER_FILES,
            bytes: MAX_REORDER_BYTES,
        }
    }
}

/// A sequence number that was already drained or is already buffered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReorderError {
    Duplicate(u64),
    Stale(u64),
}

impl std::fmt::Display for ReorderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Duplicate(seq) => write!(f, "duplicate parse result for seq {seq}"),
            Self::Stale(seq) => write!(f, "stale parse result for seq {seq}"),
        }
    }
}

/// Pure in-order reassembly buffer. No I/O, no locking.
pub(crate) struct ReorderBuffer<T> {
    next: u64,
    pending: BTreeMap<u64, T>,
    high_water: usize,
}

impl<T> ReorderBuffer<T> {
    pub(crate) fn new() -> Self {
        Self {
            next: 0,
            pending: BTreeMap::new(),
            high_water: 0,
        }
    }

    /// The lowest sequence number not yet returned.
    pub(crate) fn next(&self) -> u64 {
        self.next
    }

    /// Number of out-of-order items waiting for a gap to fill.
    pub(crate) fn buffered(&self) -> usize {
        self.pending.len()
    }

    /// Largest number of items ever buffered at once.
    pub(crate) fn high_water(&self) -> usize {
        self.high_water
    }

    /// Distinct sequence numbers accepted so far.
    pub(crate) fn received(&self) -> u64 {
        self.next + self.pending.len() as u64
    }

    /// Accepts `item` at `seq` and returns the consecutive run starting at
    /// [`next`](Self::next), in order (possibly empty).
    pub(crate) fn push(&mut self, seq: u64, item: T) -> Result<Vec<(u64, T)>, ReorderError> {
        if seq < self.next {
            return Err(ReorderError::Stale(seq));
        }
        if self.pending.contains_key(&seq) {
            return Err(ReorderError::Duplicate(seq));
        }
        self.pending.insert(seq, item);
        self.high_water = self.high_water.max(self.pending.len());
        let mut ready = Vec::new();
        while let Some(item) = self.pending.remove(&self.next) {
            ready.push((self.next, item));
            self.next += 1;
        }
        Ok(ready)
    }
}

/// Counters exposed to tests and to the reorder summary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AdmissionSnapshot {
    /// Slots handed to workers so far.
    pub(crate) taken: u64,
    /// Bytes currently charged to taken-but-undrained slots.
    pub(crate) outstanding_bytes: u64,
    /// Workers currently waiting for admission (read by tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) parked: usize,
    /// Admission was closed (end, failure, or shutdown; read by tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) closed: bool,
    /// Largest `outstanding_bytes` seen.
    pub(crate) high_water_bytes: u64,
    /// Largest number of taken-but-undrained slots seen.
    pub(crate) high_water_files: u64,
}

struct AdmissionState {
    total: u64,
    /// Lowest undrained sequence number.
    next_commit: u64,
    /// Next sequence number to hand out.
    next_dispatch: u64,
    outstanding_bytes: u64,
    /// Current charge of each taken-but-undrained slot.
    charges: HashMap<u64, u64>,
    closed: bool,
    parked: usize,
    high_water_bytes: u64,
    high_water_files: u64,
}

/// Shared admission control: an in-order cursor plus count and byte credit.
pub(crate) struct Admission {
    state: Mutex<AdmissionState>,
    wake: Condvar,
    bounds: ReorderBounds,
}

impl Admission {
    pub(crate) fn new(total: u64, bounds: ReorderBounds) -> Self {
        Self {
            state: Mutex::new(AdmissionState {
                total,
                next_commit: 0,
                next_dispatch: 0,
                outstanding_bytes: 0,
                charges: HashMap::new(),
                closed: false,
                parked: 0,
                high_water_bytes: 0,
                high_water_files: 0,
            }),
            wake: Condvar::new(),
            bounds,
        }
    }

    /// Locks the state. Poisoning cannot leave the counters half-updated (no
    /// code panics while holding the lock), but a poisoned lock is still
    /// treated as closed so every worker stops taking new files.
    fn lock(&self) -> MutexGuard<'_, AdmissionState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                guard.closed = true;
                guard
            }
        }
    }

    /// Takes the next sequence number, waiting while it is outside the
    /// window. Returns `None` when every file was handed out or admission is
    /// closed. `reserve(seq)` gives the byte reservation for that slot and
    /// `on_take(seq)` runs inside the same critical section, after the cursor
    /// advanced, so the caller can arm its delivery guard before anything
    /// else can fail.
    pub(crate) fn take<G>(
        &self,
        reserve: impl Fn(u64) -> u64,
        on_take: impl FnOnce(u64) -> G,
    ) -> Option<G> {
        let mut state = self.lock();
        loop {
            if state.closed || state.next_dispatch >= state.total {
                return None;
            }
            let seq = state.next_dispatch;
            let is_head = seq == state.next_commit;
            let in_window = seq < state.next_commit.saturating_add(self.bounds.files)
                && state.outstanding_bytes < self.bounds.bytes;
            if is_head || in_window {
                state.next_dispatch += 1;
                let guard = on_take(seq);
                let reservation = reserve(seq);
                state.charges.insert(seq, reservation);
                state.outstanding_bytes = state.outstanding_bytes.saturating_add(reservation);
                state.high_water_bytes = state.high_water_bytes.max(state.outstanding_bytes);
                let in_flight = state.next_dispatch - state.next_commit;
                state.high_water_files = state.high_water_files.max(in_flight);
                return Some(guard);
            }
            state.parked += 1;
            state = match self.wake.wait(state) {
                Ok(guard) => guard,
                Err(poisoned) => {
                    let mut guard = poisoned.into_inner();
                    guard.closed = true;
                    guard
                }
            };
            state.parked -= 1;
        }
    }

    /// Replaces a slot's reservation with its settled payload estimate.
    pub(crate) fn settle(&self, seq: u64, settled: u64) {
        let mut state = self.lock();
        if let Some(charge) = state.charges.get_mut(&seq) {
            let previous = std::mem::replace(charge, settled);
            state.outstanding_bytes = state
                .outstanding_bytes
                .saturating_sub(previous)
                .saturating_add(settled);
            state.high_water_bytes = state.high_water_bytes.max(state.outstanding_bytes);
        }
    }

    /// The collector handled `seq`: release its credit, advance the head and
    /// wake parked workers.
    pub(crate) fn drained(&self, seq: u64) {
        let mut state = self.lock();
        if let Some(charge) = state.charges.remove(&seq) {
            state.outstanding_bytes = state.outstanding_bytes.saturating_sub(charge);
        }
        state.next_commit = state.next_commit.max(seq + 1);
        drop(state);
        self.wake.notify_all();
    }

    /// Stop handing out files and wake every parked worker.
    pub(crate) fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        drop(state);
        self.wake.notify_all();
    }

    pub(crate) fn snapshot(&self) -> AdmissionSnapshot {
        let state = self.lock();
        AdmissionSnapshot {
            taken: state.next_dispatch,
            outstanding_bytes: state.outstanding_bytes,
            parked: state.parked,
            closed: state.closed,
            high_water_bytes: state.high_water_bytes,
            high_water_files: state.high_water_files,
        }
    }
}

/// On-disk size plus the fixed overhead; the overhead alone when metadata
/// cannot be read.
pub(crate) fn reservation_for(path: &Path) -> u64 {
    std::fs::metadata(path)
        .map(|m| m.len())
        .unwrap_or(0)
        .saturating_add(PER_FILE_OVERHEAD_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reorder_buffer_drains_out_of_order_pushes_in_sequence() {
        let mut buf = ReorderBuffer::new();
        assert!(buf.push(2, 'c').unwrap().is_empty());
        assert!(buf.push(1, 'b').unwrap().is_empty());
        assert_eq!(buf.buffered(), 2);
        assert_eq!(
            buf.push(0, 'a').unwrap(),
            vec![(0, 'a'), (1, 'b'), (2, 'c')]
        );
        assert_eq!(buf.next(), 3);
        assert_eq!(buf.push(3, 'd').unwrap(), vec![(3, 'd')]);
        assert_eq!(buf.high_water(), 3);
        assert_eq!(buf.received(), 4);
    }

    #[test]
    fn reorder_buffer_rejects_duplicate_and_stale_seq() {
        let mut buf = ReorderBuffer::new();
        assert!(buf.push(1, 1).unwrap().is_empty());
        assert_eq!(buf.push(1, 1), Err(ReorderError::Duplicate(1)));
        assert_eq!(buf.push(0, 0).unwrap().len(), 2);
        assert_eq!(buf.push(0, 0), Err(ReorderError::Stale(0)));
    }

    #[test]
    fn admission_count_high_water_never_exceeds_window() {
        let window = 4;
        let admission = Admission::new(
            20,
            ReorderBounds {
                files: window,
                bytes: u64::MAX,
            },
        );
        let mut taken = Vec::new();
        // Take everything the window allows without draining.
        while admission.snapshot().taken < window {
            let seq = admission.take(|_| 1, |s| s).expect("in window");
            taken.push(seq);
        }
        assert_eq!(taken, vec![0, 1, 2, 3]);
        // Drain in order; each drain opens exactly one more slot.
        for seq in 0..16 {
            admission.drained(seq);
            let next = admission.take(|_| 1, |s| s).expect("slot opened");
            assert_eq!(next, seq + window);
        }
        let snap = admission.snapshot();
        assert!(snap.high_water_files <= window, "{snap:?}");
        assert_eq!(snap.taken, 20);
        assert!(admission.take(|_| 1, |s| s).is_none(), "cursor exhausted");
    }

    #[test]
    fn admission_always_admits_head_even_over_byte_budget() {
        let admission = Admission::new(
            3,
            ReorderBounds {
                files: 8,
                bytes: 10,
            },
        );
        assert_eq!(admission.take(|_| 1_000, |s| s), Some(0));
        admission.drained(0);
        // Head again (seq 1 == next_commit) although the reservation is huge.
        assert_eq!(admission.take(|_| 1_000, |s| s), Some(1));
        assert_eq!(admission.snapshot().outstanding_bytes, 1_000);
    }

    #[test]
    fn admission_close_releases_parked_taker() {
        let admission =
            std::sync::Arc::new(Admission::new(10, ReorderBounds { files: 1, bytes: 1 }));
        assert_eq!(admission.take(|_| 0, |s| s), Some(0));
        let waiter = {
            let admission = admission.clone();
            std::thread::spawn(move || admission.take(|_| 0, |s| s))
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while admission.snapshot().parked != 1 {
            assert!(std::time::Instant::now() < deadline, "taker never parked");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        admission.close();
        assert_eq!(waiter.join().expect("join"), None);
    }
}
