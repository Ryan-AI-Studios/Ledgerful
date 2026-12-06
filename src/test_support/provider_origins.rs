//! Test-only provider-origin overrides (0614 §3.0, lib lane only).
//!
//! [`TestProviderOrigins`] points the built-in Gemini and OpenRouter origins at
//! a loopback [`super::conn_probe::ConnProbe`] and makes named test hosts (such
//! as `model.test`) resolve to `127.0.0.1` in the model resolver, so a
//! remote-labelled URL is observable without DNS. Process-global: hold it only
//! in `#[serial_test::serial(env)]` tests. Subprocess tests cannot use it.

use std::sync::Mutex;

#[derive(Debug, Clone, Default)]
struct Overrides {
    gemini_base: Option<String>,
    openrouter_base: Option<String>,
    test_hosts: Vec<String>,
}

static OVERRIDES: Mutex<Option<Overrides>> = Mutex::new(None);

fn with_overrides<T>(f: impl FnOnce(&mut Option<Overrides>) -> T) -> T {
    let mut guard = OVERRIDES.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// Overridden Gemini models base (`…/v1beta/models`), if a guard is installed.
pub(crate) fn gemini_base() -> Option<String> {
    with_overrides(|o| o.as_ref().and_then(|o| o.gemini_base.clone()))
}

/// Overridden OpenRouter default base (`…/api/v1`), if a guard is installed.
pub(crate) fn openrouter_base() -> Option<String> {
    with_overrides(|o| o.as_ref().and_then(|o| o.openrouter_base.clone()))
}

/// True when `host` (ASCII case-insensitive) is a registered test host.
pub(crate) fn is_test_host(host: &str) -> bool {
    with_overrides(|o| {
        o.as_ref()
            .is_some_and(|o| o.test_hosts.iter().any(|h| h.eq_ignore_ascii_case(host)))
    })
}

/// RAII guard: installs overrides on construction, clears them on drop.
pub(crate) struct TestProviderOrigins {
    _private: (),
}

impl TestProviderOrigins {
    pub(crate) fn new() -> Self {
        with_overrides(|o| *o = Some(Overrides::default()));
        Self { _private: () }
    }

    /// Gemini built-in origin → `base` (the models base, e.g. `http://127.0.0.1:p/v1beta/models`).
    pub(crate) fn gemini(self, base: &str) -> Self {
        with_overrides(|o| {
            if let Some(o) = o.as_mut() {
                o.gemini_base = Some(base.to_string());
            }
        });
        self
    }

    /// OpenRouter built-in default base → `base`.
    pub(crate) fn openrouter(self, base: &str) -> Self {
        with_overrides(|o| {
            if let Some(o) = o.as_mut() {
                o.openrouter_base = Some(base.to_string());
            }
        });
        self
    }

    /// `host` resolves to `127.0.0.1` (port kept from the URL) in the model resolver.
    pub(crate) fn with_test_resolver(self, host: &str) -> Self {
        with_overrides(|o| {
            if let Some(o) = o.as_mut() {
                o.test_hosts.push(host.to_string());
            }
        });
        self
    }
}

impl Drop for TestProviderOrigins {
    fn drop(&mut self) {
        with_overrides(|o| *o = None);
    }
}
