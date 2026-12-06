//! Test-only log capture (0614 PR-3 round 2).
//!
//! [`install_global`] installs, once per test process, a global `fmt`
//! subscriber with the CLI's `--verbose` filter (`debug`) and the `log` bridge
//! (`tracing-log`, as `tracing_subscriber::fmt().try_init()` installs it), so
//! `ureq`'s own `log` records are captured exactly as `--verbose` would print
//! them. Nextest runs each test in its own process; under `cargo test` a
//! second install fails and the caller skips.
//!
//! [`capture_thread`] captures one closure's events on the current thread.

use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Buffer {
    type Writer = Buffer;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl Buffer {
    fn take(&self) -> String {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let text = String::from_utf8_lossy(&guard).to_string();
        guard.clear();
        text
    }
}

static GLOBAL: OnceLock<Option<Buffer>> = OnceLock::new();

/// Install the global `--verbose`-equivalent capture. `false` when another
/// global subscriber already exists (the caller should skip).
pub(crate) fn install_global() -> bool {
    GLOBAL
        .get_or_init(|| {
            let buffer = Buffer::default();
            tracing_subscriber::fmt()
                .with_env_filter(tracing_subscriber::EnvFilter::new("debug"))
                .with_writer(buffer.clone())
                .with_ansi(false)
                .try_init()
                .ok()
                .map(|()| buffer)
        })
        .is_some()
}

/// Everything captured globally since the last call.
pub(crate) fn take_global() -> String {
    GLOBAL
        .get()
        .and_then(|b| b.as_ref())
        .map(Buffer::take)
        .unwrap_or_default()
}

/// Run `f` with a thread-local `debug` capture; returns its result and the text.
pub(crate) fn capture_thread<T>(f: impl FnOnce() -> T) -> (T, String) {
    let buffer = Buffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("debug"))
        .with_writer(buffer.clone())
        .with_ansi(false)
        .finish();
    let out = tracing::subscriber::with_default(subscriber, f);
    (out, buffer.take())
}
