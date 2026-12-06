//! Test-only provider-origin overrides (0614 §3.0, lib lane only).
//!
//! [`TestProviderOrigins`] points the built-in Gemini and OpenRouter origins (and,
//! via [`TestProviderOrigins::ollama_cloud_builtin`], an Ollama Cloud origin) at
//! a loopback [`super::conn_probe::ConnProbe`] and makes named test hosts (such
//! as `model.test`) resolve to `127.0.0.1` in the model resolver, so a
//! remote-labelled URL is observable without DNS. Process-global: hold it only
//! in `#[serial_test::serial(env)]` tests. Subprocess tests cannot use it.

use std::sync::Mutex;

#[derive(Debug, Clone, Default)]
struct Overrides {
    gemini_base: Option<String>,
    openrouter_base: Option<String>,
    ollama_cloud_builtins: Vec<String>,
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

/// Extra Ollama Cloud built-in origins registered by a guard (URLs).
pub(crate) fn ollama_cloud_builtins() -> Vec<String> {
    with_overrides(|o| {
        o.as_ref()
            .map(|o| o.ollama_cloud_builtins.clone())
            .unwrap_or_default()
    })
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

    /// Register `url`'s origin as an additional Ollama Cloud built-in origin
    /// (stand-in for `https://api.ollama.com` / `https://ollama.com`).
    pub(crate) fn ollama_cloud_builtin(self, url: &str) -> Self {
        with_overrides(|o| {
            if let Some(o) = o.as_mut() {
                o.ollama_cloud_builtins.push(url.to_string());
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

/// RAII guard from [`register_ollama_cloud_builtin`]: removes its URL on drop
/// (and the whole override set when it installed it).
pub(crate) struct OllamaCloudBuiltin {
    url: String,
    installed: bool,
}

/// Additively register `url`'s origin as an Ollama Cloud built-in stand-in
/// without disturbing an existing [`TestProviderOrigins`] guard.
pub(crate) fn register_ollama_cloud_builtin(url: &str) -> OllamaCloudBuiltin {
    let installed = with_overrides(|o| {
        let installed = o.is_none();
        o.get_or_insert_with(Overrides::default)
            .ollama_cloud_builtins
            .push(url.to_string());
        installed
    });
    OllamaCloudBuiltin {
        url: url.to_string(),
        installed,
    }
}

impl Drop for OllamaCloudBuiltin {
    fn drop(&mut self) {
        with_overrides(|o| {
            if self.installed {
                *o = None;
            } else if let Some(o) = o.as_mut() {
                o.ollama_cloud_builtins.retain(|u| u != &self.url);
            }
        });
    }
}
