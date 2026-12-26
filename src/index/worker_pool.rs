use crate::index::bindings::FileBinding;
use crate::index::reorder::{Admission, PER_FILE_OVERHEAD_BYTES, ReorderBounds, reservation_for};
use crate::index::types::{ProjectFile, ProjectSymbol};
use camino::{Utf8Path, Utf8PathBuf};
use crossbeam::channel::{Receiver, Sender, unbounded};
use indicatif::ProgressBar;
use miette::Result;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::thread::JoinHandle;

/// Payload for a successfully parsed source file (boxed in [`JobResult`] for size).
pub struct ParsedFileJob {
    pub file: ProjectFile,
    pub symbols: Vec<ProjectSymbol>,
    pub bindings: Vec<FileBinding>,
    /// Encoding-aware source captured during `analyze_file` (DoD-1b).
    pub content: Option<Arc<str>>,
    /// Derived rows of this file, when the run derives them.
    pub(crate) rows: Option<crate::index::derived_rows::FileRows>,
}

pub enum JobResult {
    Parsed(Box<ParsedFileJob>),
    Indexed(i64), // file_id
    Enriched,
    Failure(Utf8PathBuf, String),
}

/// Outcome of one input file, tagged with its input position (0619).
pub(crate) enum SeqOutcome {
    Parsed(Box<ParsedFileJob>),
    /// The parser returned `Err` (a counted parse failure).
    Failed(String),
    /// The parse panicked (an index error).
    Panicked(String),
    /// The worker gave up the slot without a result (an index error).
    Lost(&'static str),
}

pub(crate) struct SeqMsg {
    pub(crate) seq: u64,
    pub(crate) path: Utf8PathBuf,
    pub(crate) outcome: SeqOutcome,
}

pub(crate) const LOST_REASON: &str = "worker exited without a result";

/// Hook run on the worker before each parse (tests use it to delay or hold a
/// file).
pub(crate) type BeforeParse = Arc<dyn Fn(&Utf8Path) + Send + Sync>;

/// Test-only worker faults, injected at one sequence number.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    /// Panic inside the parse (caught: delivered as `Panicked`).
    PanicInParser,
    /// Panic after the parse, outside the caught region (the slot guard
    /// delivers `Lost` while the thread unwinds).
    PanicAfterTake,
    /// Drop the slot without sending (the slot guard delivers `Lost`).
    DropWithoutSend,
}

/// Options for [`WorkerPool::process_parsing_with`].
#[derive(Clone, Default)]
pub(crate) struct ParseOptions {
    pub(crate) bounds: ReorderBounds,
    pub(crate) before_parse: Option<BeforeParse>,
    #[cfg(test)]
    pub(crate) fault: Option<(u64, Fault)>,
    /// Receives the admission handle before any worker starts.
    #[cfg(test)]
    pub(crate) admission_probe: Option<Arc<std::sync::OnceLock<Arc<Admission>>>>,
    /// Incremented when a worker starts, decremented when it exits.
    #[cfg(test)]
    pub(crate) live_workers: Option<Arc<std::sync::atomic::AtomicUsize>>,
    /// Called by the collector with each arrival's seq, in arrival order.
    #[cfg(test)]
    pub(crate) on_arrival: Option<Arc<dyn Fn(u64) + Send + Sync>>,
}

/// Parse results for one run, in input order once reassembled by the
/// collector. Dropping it closes admission and joins every worker.
pub struct ParseStream {
    rx: Receiver<SeqMsg>,
    admission: Arc<Admission>,
    total: u64,
    workers: Vec<JoinHandle<()>>,
    #[cfg(test)]
    on_arrival: Option<Arc<dyn Fn(u64) + Send + Sync>>,
}

impl ParseStream {
    /// Next result in arrival order; `None` once every worker has exited.
    pub(crate) fn recv(&self) -> Option<SeqMsg> {
        self.rx.recv().ok()
    }

    pub(crate) fn total(&self) -> u64 {
        self.total
    }

    pub(crate) fn admission(&self) -> &Admission {
        &self.admission
    }

    #[cfg(test)]
    pub(crate) fn observe_arrival(&self, seq: u64) {
        if let Some(observer) = &self.on_arrival {
            observer(seq);
        }
    }

    #[cfg(not(test))]
    pub(crate) fn observe_arrival(&self, _seq: u64) {}

    /// Close admission, wake parked workers and join them. Each worker
    /// finishes at most its current file. A worker thread that panicked is
    /// reported as an error, never re-raised.
    pub(crate) fn shutdown(&mut self) -> Result<()> {
        self.admission.close();
        let mut panicked = 0usize;
        for handle in self.workers.drain(..) {
            if handle.join().is_err() {
                panicked += 1;
            }
        }
        if panicked > 0 {
            return Err(miette::miette!(
                "index worker pool: {panicked} worker thread(s) panicked"
            ));
        }
        Ok(())
    }

    /// Collector-only stream fed by a raw sender (no workers), for driving
    /// the disconnect paths directly.
    #[cfg(test)]
    pub(crate) fn from_channel(rx: Receiver<SeqMsg>, total: u64) -> Self {
        Self {
            rx,
            admission: Arc::new(Admission::new(total, ReorderBounds::default())),
            total,
            workers: Vec::new(),
            on_arrival: None,
        }
    }
}

impl Drop for ParseStream {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// A taken slot. Dropping it undelivered sends `Lost`, so every taken
/// sequence number reaches the collector exactly once, even when the worker
/// returns early or unwinds.
struct SlotGuard {
    seq: u64,
    path: Utf8PathBuf,
    tx: Sender<SeqMsg>,
    delivered: bool,
}

impl SlotGuard {
    fn deliver(mut self, outcome: SeqOutcome) {
        self.delivered = true;
        // The channel is unbounded: `send` never blocks. A closed receiver
        // means the collector already stopped; nothing to report to.
        let _ = self.tx.send(SeqMsg {
            seq: self.seq,
            path: std::mem::take(&mut self.path),
            outcome,
        });
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if !self.delivered {
            let _ = self.tx.send(SeqMsg {
                seq: self.seq,
                path: std::mem::take(&mut self.path),
                outcome: SeqOutcome::Lost(LOST_REASON),
            });
        }
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic>".to_string()
    }
}

/// Deterministic size estimate of a result held between parse and drain
/// (not allocator truth).
fn approx_bytes(path: &Utf8Path, outcome: &SeqOutcome) -> u64 {
    let path_bytes = path.as_str().len() as u64;
    match outcome {
        SeqOutcome::Parsed(job) => {
            let content = job.content.as_ref().map_or(0, |c| c.len()) as u64;
            let symbols: u64 = job
                .symbols
                .iter()
                .map(|s| {
                    (std::mem::size_of::<ProjectSymbol>()
                        + s.qualified_name.len()
                        + s.symbol_name.len()
                        + s.symbol_kind.len()
                        + s.entrypoint_kind.len()
                        + s.last_indexed_at.len()
                        + s.visibility.as_ref().map_or(0, String::len)
                        + s.signature_hash.as_ref().map_or(0, String::len)
                        + s.metadata.as_ref().map_or(0, String::len)
                        + s.evidence.as_ref().map_or(0, String::len)) as u64
                })
                .sum();
            // Owned strings count too: one grouped import can copy a long
            // module path into hundreds of bindings (Codex round 1, P2).
            let bindings: u64 = job
                .bindings
                .iter()
                .map(|b| {
                    (std::mem::size_of::<FileBinding>()
                        + b.bound_name.len()
                        + b.source_path.len()
                        + b.binding_kind.len()) as u64
                })
                .sum();
            let f = &job.file;
            let file = (std::mem::size_of::<ParsedFileJob>()
                + f.file_path.len()
                + f.language.as_ref().map_or(0, String::len)
                + f.content_hash.as_ref().map_or(0, String::len)
                + f.git_blob_oid.as_ref().map_or(0, String::len)
                + f.parser_version.len()
                + f.parse_status.len()
                + f.last_indexed_at.len()) as u64;
            content + symbols + bindings + file + path_bytes
        }
        SeqOutcome::Failed(msg) | SeqOutcome::Panicked(msg) => msg.len() as u64 + path_bytes,
        SeqOutcome::Lost(reason) => reason.len() as u64 + path_bytes,
    }
}

pub struct WorkerPool {
    num_threads: usize,
}

impl WorkerPool {
    pub fn new(num_threads: usize) -> Self {
        Self {
            num_threads: if num_threads == 0 {
                rayon::current_num_threads().clamp(1, 4)
            } else {
                num_threads
            },
        }
    }

    pub(crate) fn resolved_threads(&self) -> usize {
        self.num_threads
    }

    /// Parse `files` on `num_threads` workers. Results carry their input
    /// position so the collector can write them in input order (0619).
    pub fn process_parsing<F>(
        &self,
        files: Vec<Utf8PathBuf>,
        pb: Option<ProgressBar>,
        parser: F,
    ) -> Result<ParseStream>
    where
        F: Fn(&camino::Utf8Path) -> Result<ParsedFileJob> + Send + Sync + 'static,
    {
        self.process_parsing_with(files, pb, parser, ParseOptions::default())
    }

    pub(crate) fn process_parsing_with<F>(
        &self,
        files: Vec<Utf8PathBuf>,
        pb: Option<ProgressBar>,
        parser: F,
        options: ParseOptions,
    ) -> Result<ParseStream>
    where
        F: Fn(&camino::Utf8Path) -> Result<ParsedFileJob> + Send + Sync + 'static,
    {
        let (tx, rx) = unbounded();
        let total = files.len() as u64;
        let admission = Arc::new(Admission::new(total, options.bounds));
        #[cfg(test)]
        if let Some(probe) = &options.admission_probe {
            let _ = probe.set(admission.clone());
        }
        let shared = Arc::new(WorkerShared {
            files,
            parser,
            pb,
            options,
        });

        let mut stream = ParseStream {
            rx,
            admission: admission.clone(),
            total,
            workers: Vec::with_capacity(self.num_threads),
            #[cfg(test)]
            on_arrival: shared.options.on_arrival.clone(),
        };
        for index in 0..self.num_threads.max(1) {
            let shared = shared.clone();
            let admission = admission.clone();
            let tx = tx.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("ledgerful-parse-{index}"))
                .stack_size(crate::index::syntax_tree::STACK_BYTES)
                .spawn(move || worker_loop(&shared, &admission, &tx));
            match spawned {
                Ok(handle) => stream.workers.push(handle),
                Err(e) => {
                    // Dropping the stream closes admission and joins the
                    // workers already started.
                    drop(stream);
                    return Err(miette::miette!("Failed to start index worker: {e}"));
                }
            }
        }
        // Only workers hold senders now: the channel disconnects when the
        // last worker exits.
        drop(tx);
        Ok(stream)
    }
}

struct WorkerShared<F> {
    files: Vec<Utf8PathBuf>,
    parser: F,
    pb: Option<ProgressBar>,
    options: ParseOptions,
}

#[cfg(test)]
struct LiveWorker(Option<Arc<std::sync::atomic::AtomicUsize>>);

#[cfg(test)]
impl LiveWorker {
    fn enter(counter: Option<Arc<std::sync::atomic::AtomicUsize>>) -> Self {
        if let Some(c) = &counter {
            c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        Self(counter)
    }
}

#[cfg(test)]
impl Drop for LiveWorker {
    fn drop(&mut self) {
        if let Some(c) = &self.0 {
            c.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

fn worker_loop<F>(shared: &WorkerShared<F>, admission: &Admission, tx: &Sender<SeqMsg>)
where
    F: Fn(&camino::Utf8Path) -> Result<ParsedFileJob>,
{
    #[cfg(test)]
    let _live = LiveWorker::enter(shared.options.live_workers.clone());
    loop {
        let slot = admission.take(
            |seq| {
                shared
                    .files
                    .get(seq as usize)
                    .map_or(PER_FILE_OVERHEAD_BYTES, |p| {
                        reservation_for(p.as_std_path())
                    })
            },
            |seq| SlotGuard {
                seq,
                path: shared.files.get(seq as usize).cloned().unwrap_or_default(),
                tx: tx.clone(),
                delivered: false,
            },
        );
        let Some(slot) = slot else {
            return;
        };
        let seq = slot.seq;
        #[cfg(test)]
        let fault = shared
            .options
            .fault
            .and_then(|(at, fault)| (at == seq).then_some(fault));

        let caught = catch_unwind(AssertUnwindSafe(|| {
            if let Some(hook) = &shared.options.before_parse {
                hook(&slot.path);
            }
            #[cfg(test)]
            if fault == Some(Fault::PanicInParser) {
                panic!("injected parser panic");
            }
            match (shared.parser)(&slot.path) {
                Ok(job) => SeqOutcome::Parsed(Box::new(job)),
                Err(e) => SeqOutcome::Failed(e.to_string()),
            }
        }));
        let outcome = match caught {
            Ok(outcome) => outcome,
            Err(payload) => SeqOutcome::Panicked(panic_message(payload.as_ref())),
        };

        #[cfg(test)]
        match fault {
            Some(Fault::PanicAfterTake) => panic!("injected panic after take"),
            Some(Fault::DropWithoutSend) => {
                drop(slot);
                continue;
            }
            _ => {}
        }

        admission.settle(
            seq,
            approx_bytes(&slot.path, &outcome).saturating_add(PER_FILE_OVERHEAD_BYTES),
        );
        slot.deliver(outcome);
        // After the enqueue, as before 0619: progress counts delivered results.
        if let Some(pb) = &shared.pb {
            pb.inc(1);
        }
    }
}

#[cfg(test)]
mod tests {
    mod env_guard {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/integration/common/env_guard.rs"
        ));
    }
    use super::*;
    use env_guard::TempEnv;
    use serial_test::serial;

    #[test]
    #[serial(env)]
    fn resolved_threads_auto_cap_at_most_four() {
        let auto = WorkerPool::new(0).resolved_threads();
        assert!(
            (1..=4).contains(&auto),
            "new(0) must resolve to 1..=4, got {auto}"
        );

        let _guard = TempEnv::set("RAYON_NUM_THREADS", "32");
        let high = WorkerPool::new(0).resolved_threads();
        assert!(
            (1..=4).contains(&high),
            "new(0) with RAYON_NUM_THREADS=32 must still cap at 1..=4, got {high}"
        );

        assert_eq!(
            WorkerPool::new(8).resolved_threads(),
            8,
            "non-zero new(n) honors n"
        );
    }

    #[test]
    fn slot_guard_sends_lost_when_dropped_undelivered() {
        let (tx, rx) = unbounded();
        drop(SlotGuard {
            seq: 3,
            path: Utf8PathBuf::from("src/a.rs"),
            tx,
            delivered: false,
        });
        let msg = rx.recv().expect("lost message");
        assert_eq!(msg.seq, 3);
        assert_eq!(msg.path, Utf8PathBuf::from("src/a.rs"));
        assert!(matches!(msg.outcome, SeqOutcome::Lost(LOST_REASON)));
        assert!(rx.recv().is_err(), "exactly one message");
    }

    #[test]
    fn slot_guard_drop_ignores_closed_receiver() {
        let (tx, rx) = unbounded::<SeqMsg>();
        drop(rx);
        drop(SlotGuard {
            seq: 0,
            path: Utf8PathBuf::from("x"),
            tx,
            delivered: false,
        });
    }

    #[test]
    fn panic_message_downcasts_str_and_string() {
        let s: Box<dyn std::any::Any + Send> = Box::new("boom");
        assert_eq!(panic_message(s.as_ref()), "boom");
        let s: Box<dyn std::any::Any + Send> = Box::new(String::from("bang"));
        assert_eq!(panic_message(s.as_ref()), "bang");
        let s: Box<dyn std::any::Any + Send> = Box::new(7u8);
        assert_eq!(panic_message(s.as_ref()), "<non-string panic>");
    }
}
