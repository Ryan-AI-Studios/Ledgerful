//! Model network choke point (track 0614).
//!
//! Every model HTTP agent and every model reachability probe is obtained from
//! an [`AuthorizedTarget`], which only [`authorize`] can construct. The gate
//! order is fixed: **offline → origin → probe → request**. Under a truthy
//! `LEDGERFUL_NO_NETWORK`, [`authorize`] refuses before any DNS lookup or TCP
//! connect, for every destination including endpoints labelled local (0614
//! D2). The origin gate (0614 D1, [`authorize_origin`]) then decides whether
//! this destination may be contacted at all and with which credential:
//!
//! - a provider key goes only to its provider's own built-in origin;
//! - a dedicated endpoint key goes only to the exact origin of the process-env
//!   URL it is paired with (`https` unless loopback);
//! - a credential-free request may go to loopback, to a built-in origin of the
//!   same provider, or to another origin only when the host named it (a
//!   process-env URL variable or `LEDGERFUL_MODEL_ALLOWED_ORIGINS`).
//!
//! A refused destination is never resolved, probed or connected. Model agents
//! follow no redirects; callers refuse any 3xx on a model POST
//! ([`refuse_redirect`]) and follow same-origin redirects only on GET probes
//! ([`get_same_origin`]).
//!
//! Model HTTP agents resolve names through [`resolver`]. Readiness probes
//! resolve remote names through a bounded worker pool. Both map `localhost`
//! statically to loopback and test builds also map registered test hosts to
//! loopback.
//!
//! Loopback-only callers (the commit-msg hook's intent drafter, 0614 D3) use
//! [`authorize_loopback`] instead: offline flag, then a verified loopback URL,
//! then one agent with a static loopback resolver (no DNS), no redirects, no
//! proxy and a single absolute deadline.
//!
//! `model_egress_structurally_pinned` (client tests) fails if a model agent or
//! socket probe is built anywhere else.

use crate::config::machine::AnswersMode;
use crate::config::model::Provider;
use crate::config::model::credentials::{ALLOWED_ORIGINS_ENV, PROCESS_URL_VARS, http_origin};
use crate::local_model::cloud_policy::{
    CLOUD_POLICY_FORBIDDEN_CODE, MODEL_NETWORK_DISABLED_MSG, model_network_disabled_error,
};
use std::fmt;
use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

/// The credential a request to a model destination would carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EgressCredential {
    /// No credential (local model, embeddings, rerank, probes).
    None,
    /// A provider API key (config, process env or repository `.env`).
    ProviderKey,
    /// A dedicated endpoint key paired with exactly this origin.
    EndpointKey { paired_origin: url::Origin },
}

/// No credential (shared value for [`ModelTarget::model`]).
pub(crate) static NO_CREDENTIAL: EgressCredential = EgressCredential::None;

/// A model destination about to be contacted.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ModelTarget<'a> {
    /// Base URL (or full URL) of the model endpoint.
    pub url: &'a str,
    /// Human label for diagnostics (e.g. "Local model server").
    pub label: &'a str,
    /// The provider whose built-in origin this request may use; `None` for
    /// local model, embedding and rerank destinations.
    pub provider: Option<Provider>,
    /// What the request carries.
    pub credential: &'a EgressCredential,
}

impl<'a> ModelTarget<'a> {
    /// A credential-free, provider-less destination (local model, embeddings,
    /// rerank, probes).
    pub(crate) fn model(url: &'a str, label: &'a str) -> Self {
        Self {
            url,
            label,
            provider: None,
            credential: &NO_CREDENTIAL,
        }
    }
}

/// Per-agent ureq timeouts; `None` keeps ureq's default for that phase.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ModelTimeouts {
    pub connect: Option<Duration>,
    pub read: Option<Duration>,
    pub write: Option<Duration>,
}

/// Why a model destination may not be contacted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EgressRefusal {
    /// `LEDGERFUL_NO_NETWORK` is truthy.
    NoNetwork,
    /// The origin gate refused this destination/credential pair. Holds the
    /// full `cloud_policy_forbidden: …` text (origin only, never the URL).
    Origin(String),
}

impl EgressRefusal {
    /// The reason without the offline error code (optional-path skips). For
    /// origin refusals this is the full refusal text.
    pub(crate) fn reason(&self) -> &str {
        match self {
            EgressRefusal::NoNetwork => MODEL_NETWORK_DISABLED_MSG,
            EgressRefusal::Origin(text) => text,
        }
    }
}

impl fmt::Display for EgressRefusal {
    /// The required-call error text (`cloud_policy_forbidden: …`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EgressRefusal::NoNetwork => f.write_str(&model_network_disabled_error()),
            EgressRefusal::Origin(text) => f.write_str(text),
        }
    }
}

/// A destination that passed [`authorize`]. Private fields: the only way to
/// get a model agent or a model probe. Holds the host and effective port of
/// the URL the gate parsed, so the probe contacts exactly what was approved.
#[derive(Debug)]
pub(crate) struct AuthorizedTarget {
    host: url::Host<String>,
    port: u16,
    origin: String,
    label: String,
}

/// The offline gate alone (first gate of [`authorize`]), for entry points that
/// must refuse before choosing any destination.
pub(crate) fn check_offline() -> Result<(), EgressRefusal> {
    if crate::util::network::network_disabled_from_env() {
        return Err(EgressRefusal::NoNetwork);
    }
    Ok(())
}

/// Gate a model destination: offline flag, then origin binding. Refuses with
/// zero DNS/TCP.
pub(crate) fn authorize(target: &ModelTarget<'_>) -> Result<AuthorizedTarget, EgressRefusal> {
    if let Err(refusal) = check_offline() {
        tracing::debug!(endpoint = %target.label, "model network refused: LEDGERFUL_NO_NETWORK");
        return Err(refusal);
    }
    let parsed = match authorize_url(target.url, target.provider, target.credential) {
        Ok(parsed) => parsed,
        Err(text) => {
            tracing::debug!(endpoint = %target.label, "model network refused: origin not authorized");
            return Err(EgressRefusal::Origin(text));
        }
    };
    let (Some(host), Some(port)) = (parsed.host(), parsed.port_or_known_default()) else {
        return Err(EgressRefusal::Origin(format!(
            "{CLOUD_POLICY_FORBIDDEN_CODE}: model endpoint (no host) is not authorized for {} (the URL names no host).",
            provider_name(target.provider)
        )));
    };
    Ok(AuthorizedTarget {
        host: host.to_owned(),
        port,
        origin: parsed.origin().ascii_serialization(),
        label: target.label.to_string(),
    })
}

// ---------------------------------------------------------------------------
// Origin binding (0614 D1)
// ---------------------------------------------------------------------------

/// Built-in HTTPS origins of each provider (derived from the provider URL
/// seams so tests can redirect them to loopback stand-ins).
pub(crate) fn builtin_provider_origins() -> Vec<(Provider, url::Origin)> {
    let mut origins = Vec::new();
    if let Some(origin) = http_origin(&crate::gemini::api_base()) {
        origins.push((Provider::Gemini, origin));
    }
    if let Some(origin) = http_origin(&crate::local_model::client::openrouter_default_base()) {
        origins.push((Provider::OpenRouter, origin));
    }
    for url in ["https://api.ollama.com", "https://ollama.com"] {
        if let Some(origin) = http_origin(url) {
            origins.push((Provider::OllamaCloud, origin));
        }
    }
    #[cfg(test)]
    for url in crate::test_support::provider_origins::ollama_cloud_builtins() {
        if let Some(origin) = http_origin(&url) {
            origins.push((Provider::OllamaCloud, origin));
        }
    }
    origins
}

/// True when `origin` is a built-in origin of `provider`.
pub(crate) fn is_builtin_origin(provider: Provider, origin: &url::Origin) -> bool {
    builtin_provider_origins()
        .iter()
        .any(|(p, o)| *p == provider && o == origin)
}

/// Origins of model URLs in the currently loaded host-controlled config file
/// (the user / global default config outside the repository; see
/// `config::load::read_default_template`). Replaced on every config load.
static HOST_CONFIG_ORIGINS: std::sync::Mutex<HostConfigRegistry> =
    std::sync::Mutex::new(HostConfigRegistry {
        published_seq: 0,
        origins: Vec::new(),
        answers: None,
    });

/// The cloud provider named with `--backend` for the running command.
static EXPLICIT_CLOUD: std::sync::Mutex<Option<Provider>> = std::sync::Mutex::new(None);

/// Keeps an explicit cloud `--backend` in force until dropped.
pub(crate) struct ExplicitCloud(Option<Provider>);

impl Drop for ExplicitCloud {
    fn drop(&mut self) {
        *EXPLICIT_CLOUD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = self.0;
    }
}

/// Let the command line's cloud `provider` stand above the machine's choice.
pub(crate) fn allow_explicit_cloud(provider: Provider) -> ExplicitCloud {
    let mut current = EXPLICIT_CLOUD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    ExplicitCloud(current.replace(provider))
}

/// The cloud provider the command line named, if any.
pub(crate) fn explicit_cloud() -> Option<Provider> {
    *EXPLICIT_CLOUD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What this machine allows for answers, `None` without a machine choice.
/// An explicit cloud backend replaces the choice; without one it changes
/// nothing.
pub(crate) fn machine_answers() -> Option<AnswersMode> {
    if let Some(mode) = answers_override() {
        return Some(mode);
    }
    let published = published_answers()?;
    Some(published.with_explicit(explicit_cloud()).primary())
}

fn published_answers() -> Option<AnswersMode> {
    HOST_CONFIG_ORIGINS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .answers
        .clone()
}

thread_local! {
    /// The one model this thread's request goes to (0751). Per thread, so a
    /// backup request never widens what another request may do.
    static ANSWERS_OVERRIDE: std::cell::RefCell<Option<AnswersMode>> =
        const { std::cell::RefCell::new(None) };
}

/// Restores the previous override when dropped.
pub(crate) struct AnswersOverride(Option<AnswersMode>);

impl Drop for AnswersOverride {
    fn drop(&mut self) {
        let previous = self.0.take();
        ANSWERS_OVERRIDE.with(|current| *current.borrow_mut() = previous);
    }
}

pub(crate) fn override_answers(mode: AnswersMode) -> AnswersOverride {
    AnswersOverride(ANSWERS_OVERRIDE.with(|current| current.borrow_mut().replace(mode)))
}

pub(crate) fn answers_override() -> Option<AnswersMode> {
    ANSWERS_OVERRIDE.with(|current| current.borrow().clone())
}

/// The backup still to be asked: none once a model was singled out, by
/// `--backend` or because this is already the backup request.
pub(crate) fn machine_backup() -> Option<AnswersMode> {
    if answers_override().is_some() || explicit_cloud().is_some() {
        return None;
    }
    published_answers()?.backup()
}

/// Whether this machine's backup applies to the command at all.
pub(crate) fn has_backup() -> bool {
    explicit_cloud().is_none() && published_answers().is_some_and(|mode| mode.backup().is_some())
}

/// The published host-config origin set and the sequence number of the load
/// that published it.
struct HostConfigRegistry {
    published_seq: u64,
    origins: Vec<url::Origin>,
    answers: Option<AnswersMode>,
}

/// Sequence of config loads, taken when a load starts.
static HOST_CONFIG_LOAD_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Start a config load: its sequence number, taken before anything is read.
pub(crate) fn begin_host_config_load() -> u64 {
    HOST_CONFIG_LOAD_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
}

/// Publish the host-config origins of the load numbered `seq` (empty for
/// repository config or a failed load), replacing the previous set so a
/// reload that drops an origin de-authorizes it. The set is built first and
/// swapped in under the lock only if `seq` is newer than the last published
/// load: a load that started earlier but finishes later is discarded.
/// Returns whether the set was published.
pub(crate) fn publish_host_config<'a>(
    seq: u64,
    urls: impl IntoIterator<Item = &'a str>,
    answers: Option<AnswersMode>,
) -> bool {
    let mut origins: Vec<url::Origin> = Vec::new();
    for origin in urls.into_iter().filter_map(http_origin) {
        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    let mut registry = HOST_CONFIG_ORIGINS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if seq <= registry.published_seq {
        return false;
    }
    registry.published_seq = seq;
    registry.origins = origins;
    registry.answers = answers;
    true
}

/// Test-only: forget every registered host-config origin.
#[cfg(test)]
pub(crate) fn clear_host_config_origins() {
    let mut registry = HOST_CONFIG_ORIGINS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    registry.origins.clear();
    registry.answers = None;
}

/// Origins the host named: the origin of every process-env model URL
/// variable, each entry of `LEDGERFUL_MODEL_ALLOWED_ORIGINS`
/// (comma-separated `scheme://host[:port]`), and the model URLs of a
/// host-controlled config file. Never read from dotenv or repository config.
pub(crate) fn host_named_origins() -> Vec<url::Origin> {
    let mut origins: Vec<url::Origin> = PROCESS_URL_VARS
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .filter_map(|value| http_origin(&value))
        .collect();
    if let Ok(list) = std::env::var(ALLOWED_ORIGINS_ENV) {
        origins.extend(
            list.split(',')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .filter_map(http_origin),
        );
    }
    origins.extend(
        HOST_CONFIG_ORIGINS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .origins
            .iter()
            .cloned(),
    );
    origins
}

fn provider_name(provider: Option<Provider>) -> &'static str {
    match provider {
        Some(Provider::Gemini) => "Gemini",
        Some(Provider::OpenRouter) => "OpenRouter",
        Some(Provider::OllamaCloud) => "Ollama Cloud",
        Some(Provider::Local) | None => "model",
    }
}

/// The D1 origin table. `Ok(())` when `url` may be contacted by a request for
/// `provider` carrying `credential`; otherwise the refusal text, which names
/// the origin only (never the path, query or userinfo).
pub(crate) fn authorize_origin(
    url: &str,
    provider: Option<Provider>,
    credential: &EgressCredential,
) -> Result<(), String> {
    authorize_url(url, provider, credential).map(|_| ())
}

/// [`authorize_origin`], returning the parsed URL the decision was made on.
fn authorize_url(
    url: &str,
    provider: Option<Provider>,
    credential: &EgressCredential,
) -> Result<url::Url, String> {
    let who = provider_name(provider);
    let refuse = |origin: &str, reason: &str| {
        format!(
            "{CLOUD_POLICY_FORBIDDEN_CODE}: model endpoint {origin} is not authorized for {who} ({reason})."
        )
    };
    let Ok(parsed) = url::Url::parse(url.trim()) else {
        return Err(refuse("(unparsable URL)", "the URL does not parse"));
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(refuse(
            "(non-http URL)",
            "only http and https endpoints are supported",
        ));
    }
    // User information is never part of a model URL; refuse it outright with
    // a fixed text (it may hold a credential or a second host name).
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(refuse(
            "(URL with user information)",
            "user information in a model URL is not supported",
        ));
    }
    if parsed.host().is_none() {
        return Err(refuse("(no host)", "the URL names no host"));
    }
    let origin = parsed.origin();
    let shown = origin.ascii_serialization();
    let loopback = parsed
        .host()
        .is_some_and(|host| classify_loopback_host(&host));
    let owners: Vec<Provider> = builtin_provider_origins()
        .into_iter()
        .filter(|(_, o)| *o == origin)
        .map(|(p, _)| p)
        .collect();

    // A dedicated endpoint key goes only to the exact origin of its paired
    // process-env URL, and never to a built-in provider origin.
    if let EgressCredential::EndpointKey { paired_origin } = credential {
        return if *paired_origin != origin {
            Err(refuse(
                &shown,
                "the dedicated endpoint key is paired with a different origin",
            ))
        } else if !owners.is_empty() {
            Err(refuse(
                &shown,
                "a dedicated endpoint key is never sent to a built-in provider origin",
            ))
        } else if !loopback && parsed.scheme() != "https" {
            Err(refuse(
                &shown,
                "a dedicated endpoint key is sent only over https to a non-loopback origin",
            ))
        } else {
            Ok(parsed)
        };
    }

    // Built-in provider origins: a stand-in on loopback in tests is still the
    // provider's origin.
    if let Some(first_owner) = owners.first() {
        return if provider.is_some_and(|p| owners.contains(&p)) {
            Ok(parsed)
        } else {
            Err(refuse(
                &shown,
                &format!("it is the {} origin", provider_name(Some(*first_owner))),
            ))
        };
    }

    match credential {
        // Endpoint keys returned above.
        EgressCredential::ProviderKey | EgressCredential::EndpointKey { .. } => Err(refuse(
            &shown,
            "a provider API key is sent only to the provider's own HTTPS origin; use a dedicated endpoint key for a custom endpoint",
        )),
        EgressCredential::None => {
            if loopback || host_named_origins().contains(&origin) {
                Ok(parsed)
            } else {
                Err(refuse(
                    &shown,
                    "set the URL in the process environment or list the origin in LEDGERFUL_MODEL_ALLOWED_ORIGINS",
                ))
            }
        }
    }
}

/// Silence tracing, and the `log` bridge that carries ureq's records, on this
/// thread while the guard lives. ureq's debug log prints request URLs and
/// every header except `Authorization`/`Cookie` (e.g. `x-goog-api-key`), so
/// model transports never run under a `--verbose` subscriber.
pub(crate) fn quiet() -> tracing::dispatcher::DefaultGuard {
    tracing::dispatcher::set_default(&tracing::Dispatch::none())
}

/// `send_json` under [`quiet`].
pub(crate) trait QuietSend {
    // ureq's own error type, unchanged for callers.
    #[allow(clippy::result_large_err)]
    fn send_json_quiet(self, body: impl serde::Serialize) -> Result<ureq::Response, ureq::Error>;
}

impl QuietSend for ureq::Request {
    fn send_json_quiet(self, body: impl serde::Serialize) -> Result<ureq::Response, ureq::Error> {
        let _quiet = quiet();
        self.send_json(body)
    }
}

/// ureq transport error text without the request URL (ureq's `Display`
/// starts with the full URL, path and query included).
///
/// A malformed header (`BadHeader`) is reported with fixed text: ureq's
/// message for it includes the header value, which may be a credential.
pub(crate) fn transport_reason(inner: &ureq::Transport) -> String {
    if inner.kind() == ureq::ErrorKind::BadHeader {
        return "invalid credential header".to_string();
    }
    let mut out = inner.kind().to_string();
    if let Some(message) = inner.message() {
        out.push_str(": ");
        out.push_str(message);
    }
    if let Some(source) = std::error::Error::source(inner) {
        out.push_str(&format!(": {source}"));
    }
    out
}

/// The origin of `url` for diagnostics and error text (never the path, query
/// or userinfo). Empty stays empty.
pub(crate) fn shown_origin(url: &str) -> String {
    if url.trim().is_empty() {
        return String::new();
    }
    url::Url::parse(url.trim())
        .ok()
        .filter(|parsed| parsed.has_host())
        .map(|parsed| parsed.origin().ascii_serialization())
        .unwrap_or_else(|| "(unparsable URL)".to_string())
}

/// `"<label> redirect refused"` for any 3xx answer to a model POST (agents
/// follow no redirects, so a 3xx arrives as a response).
pub(crate) fn refuse_redirect(label: &str, status: u16) -> Result<(), String> {
    if (300..400).contains(&status) {
        return Err(format!("{label} redirect refused"));
    }
    Ok(())
}

/// GET `url`, following a redirect only when its target has the same origin
/// as the request (at most `max_hops`). The outer `Err` is the refusal text;
/// the inner result is ureq's for the final hop.
pub(crate) fn get_same_origin(
    agent: &ureq::Agent,
    url: &str,
    max_hops: usize,
    label: &str,
) -> Result<Result<ureq::Response, ureq::Error>, String> {
    let refused = || format!("{label} redirect refused");
    let mut current = url::Url::parse(url).map_err(|_| refused())?;
    let origin = current.origin();
    let mut hops = 0;
    loop {
        let result = {
            let _quiet = quiet();
            agent.get(current.as_str()).call()
        };
        let response = match result {
            Ok(response) if (300..400).contains(&response.status()) => response,
            other => return Ok(other),
        };
        let Some(next) = response
            .header("Location")
            .and_then(|location| current.join(location).ok())
        else {
            return Err(refused());
        };
        // A redirect may not add user information (ureq would send it as a
        // Basic authorization header), even on the same origin.
        let has_userinfo = !next.username().is_empty() || next.password().is_some();
        if next.origin() != origin || has_userinfo || hops >= max_hops {
            return Err(refused());
        }
        hops += 1;
        current = next;
    }
}

impl AuthorizedTarget {
    /// ureq agent for this destination: the given timeouts, the model
    /// [`resolver`], no proxy from the environment, no redirects.
    pub(crate) fn agent(&self, timeouts: ModelTimeouts) -> ureq::Agent {
        self.agent_builder(timeouts).build()
    }

    /// [`Self::agent`] for many requests, some at a time: ureq keeps only one
    /// idle connection per host unless told otherwise.
    pub(crate) fn kept_agent(&self, timeouts: ModelTimeouts) -> ureq::Agent {
        self.agent_builder(timeouts)
            .max_idle_connections_per_host(KEPT_IDLE_CONNECTIONS)
            .build()
    }

    pub(crate) fn origin(&self) -> &str {
        &self.origin
    }

    fn agent_builder(&self, timeouts: ModelTimeouts) -> ureq::AgentBuilder {
        let mut builder = ureq::AgentBuilder::new()
            .resolver(resolver())
            .redirects(0)
            .try_proxy_from_env(false);
        if let Some(connect) = timeouts.connect {
            builder = builder.timeout_connect(connect);
        }
        if let Some(read) = timeouts.read {
            builder = builder.timeout_read(read);
        }
        if let Some(write) = timeouts.write {
            builder = builder.timeout_write(write);
        }
        builder
    }

    /// TCP reachability probe (no HTTP) to the host and effective port the
    /// gate authorized. A bounded worker pool resolves remote names before
    /// the connection attempts. The first successful connect wins.
    pub(crate) fn probe(&self, timeout: Duration) -> bool {
        #[cfg(test)]
        crate::util::network::record_probe_call();
        self.probe_using(timeout, resolver_pool, Instant::now, |addr, remaining| {
            TcpStream::connect_timeout(addr, remaining).is_ok()
        })
    }

    fn probe_using<'a>(
        &self,
        timeout: Duration,
        pool: impl FnOnce() -> Result<&'a ResolverPool, ProbeFailure>,
        now: impl FnMut() -> Instant,
        connect: impl FnMut(&SocketAddr, Duration) -> bool,
    ) -> bool {
        let result = self.probe_with_deadline(timeout, pool, now, connect);
        match result {
            Ok(()) => {
                tracing::debug!(endpoint = %self.label, origin = %self.origin, reachable = true, "model probe");
                true
            }
            Err(reason) => {
                tracing::debug!(endpoint = %self.label, origin = %self.origin, reachable = false, reason = reason.as_str(), "model probe");
                false
            }
        }
    }

    fn probe_with_deadline<'a>(
        &self,
        timeout: Duration,
        pool: impl FnOnce() -> Result<&'a ResolverPool, ProbeFailure>,
        mut now: impl FnMut() -> Instant,
        connect: impl FnMut(&SocketAddr, Duration) -> bool,
    ) -> Result<(), ProbeFailure> {
        let deadline = now().checked_add(timeout).ok_or(ProbeFailure::Deadline)?;
        if now() >= deadline {
            return Err(ProbeFailure::Deadline);
        }
        let addrs = match &self.host {
            url::Host::Ipv4(ip) => vec![SocketAddr::from((*ip, self.port))],
            url::Host::Ipv6(ip) => vec![SocketAddr::from((*ip, self.port))],
            url::Host::Domain(domain) => match static_probe_host(domain, self.port) {
                Some(addrs) => addrs,
                None => pool()?.resolve(domain, self.port, deadline)?,
            },
        };
        connect_before_deadline(&addrs, deadline, now, connect)
    }
}

/// `localhost` (ASCII case-insensitive, no trailing dot) resolves statically
/// to `127.0.0.1` then `[::1]`, so the origin gate's loopback classification
/// and the connection always agree.
fn static_localhost(host: &str, port: u16) -> Option<Vec<SocketAddr>> {
    host.eq_ignore_ascii_case("localhost").then(|| {
        vec![
            SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port)),
            SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port)),
        ]
    })
}

// A worker can remain in the OS resolver after its caller times out. There are
// at most this many workers per process, with one reserved job per worker and
// no backlog. A saturated pool fails the readiness probe closed.
const PROBE_RESOLVER_WORKERS: usize = 4;
type ResolverFn = dyn Fn(&str, u16) -> io::Result<Vec<SocketAddr>> + Send + Sync + 'static;
type WorkerStart = dyn Fn() + Send + Sync + 'static;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeFailure {
    Deadline,
    ResolverSaturated,
    ResolverUnavailable,
    ResolutionFailed,
    ConnectFailed,
}

impl ProbeFailure {
    fn as_str(self) -> &'static str {
        match self {
            Self::Deadline => "deadline",
            Self::ResolverSaturated => "resolver-saturated",
            Self::ResolverUnavailable => "resolver-unavailable",
            Self::ResolutionFailed => "resolution-failed",
            Self::ConnectFailed => "connect-failed",
        }
    }
}

fn static_probe_host(host: &str, port: u16) -> Option<Vec<SocketAddr>> {
    if let Some(addrs) = static_localhost(host, port) {
        return Some(addrs);
    }
    #[cfg(test)]
    if crate::test_support::provider_origins::is_test_host(host) {
        return Some(vec![SocketAddr::from(([127, 0, 0, 1], port))]);
    }
    None
}

struct ResolveJob {
    host: String,
    port: u16,
    deadline: Instant,
    reply: mpsc::SyncSender<Result<Vec<SocketAddr>, ProbeFailure>>,
    reservation: Reservation,
}

struct ResolverWorker {
    reserved: Arc<AtomicBool>,
    sender: mpsc::SyncSender<ResolveJob>,
}

struct ResolverPool {
    workers: Vec<ResolverWorker>,
}

// The reservation spans queued dispatch and the blocking resolver call, even
// if the request times out. It is also released if a resolver panics.
struct Reservation(Arc<AtomicBool>);
impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl ResolverPool {
    fn new(count: usize, resolver: Arc<ResolverFn>, start: Arc<WorkerStart>) -> io::Result<Self> {
        let mut workers = Vec::with_capacity(count);
        for number in 0..count {
            let (sender, receiver) = mpsc::sync_channel::<ResolveJob>(1);
            let reserved = Arc::new(AtomicBool::new(false));
            let resolver = Arc::clone(&resolver);
            let start = Arc::clone(&start);
            std::thread::Builder::new()
                .name(format!("model-dns-{number}"))
                .spawn(move || {
                    start();
                    while let Ok(job) = receiver.recv() {
                        let result = if Instant::now() >= job.deadline {
                            Err(ProbeFailure::Deadline)
                        } else {
                            match resolver(&job.host, job.port) {
                                Ok(addrs) if !addrs.is_empty() => Ok(addrs),
                                Ok(_) | Err(_) => Err(ProbeFailure::ResolutionFailed),
                            }
                        };
                        // DNS has finished, so the worker is available before
                        // the reply can wake the caller for another probe.
                        drop(job.reservation);
                        let _ = job.reply.try_send(result);
                    }
                })?;
            workers.push(ResolverWorker { reserved, sender });
        }
        Ok(Self { workers })
    }

    fn resolve(
        &self,
        host: &str,
        port: u16,
        deadline: Instant,
    ) -> Result<Vec<SocketAddr>, ProbeFailure> {
        if Instant::now() >= deadline {
            return Err(ProbeFailure::Deadline);
        }
        let mut disconnected = 0;
        for worker in &self.workers {
            if worker
                .reserved
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                continue;
            }
            let (reply, receiver) = mpsc::sync_channel(1);
            let job = ResolveJob {
                host: host.to_string(),
                port,
                deadline,
                reply,
                reservation: Reservation(Arc::clone(&worker.reserved)),
            };
            if worker.sender.try_send(job).is_err() {
                disconnected += 1;
                continue;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ProbeFailure::Deadline);
            }
            let result = match receiver.recv_timeout(remaining) {
                Ok(result) => result,
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(ProbeFailure::Deadline),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(ProbeFailure::ResolverUnavailable);
                }
            };
            return if Instant::now() >= deadline {
                Err(ProbeFailure::Deadline)
            } else {
                result
            };
        }
        if disconnected == self.workers.len() {
            Err(ProbeFailure::ResolverUnavailable)
        } else {
            Err(ProbeFailure::ResolverSaturated)
        }
    }
}

struct ResolverPoolCell {
    pool: OnceLock<Option<ResolverPool>>,
    initializing: AtomicBool,
}

impl ResolverPoolCell {
    const fn new() -> Self {
        Self {
            pool: OnceLock::new(),
            initializing: AtomicBool::new(false),
        }
    }

    fn get_or_init(
        &self,
        initialize: impl FnOnce() -> Option<ResolverPool>,
    ) -> Result<&ResolverPool, ProbeFailure> {
        if let Some(pool) = self.pool.get() {
            return pool.as_ref().ok_or(ProbeFailure::ResolverUnavailable);
        }
        if self
            .initializing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ProbeFailure::ResolverUnavailable);
        }
        // Release initialization ownership even if worker initialization panics.
        struct InitGuard<'a>(&'a AtomicBool);
        impl Drop for InitGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _guard = InitGuard(&self.initializing);
        // A prior initializer may have published just before this one acquired the flag.
        if let Some(pool) = self.pool.get() {
            return pool.as_ref().ok_or(ProbeFailure::ResolverUnavailable);
        }
        let _ = self.pool.set(initialize());
        self.pool
            .get()
            .and_then(Option::as_ref)
            .ok_or(ProbeFailure::ResolverUnavailable)
    }
}

static RESOLVER_POOL: ResolverPoolCell = ResolverPoolCell::new();

fn resolver_pool() -> Result<&'static ResolverPool, ProbeFailure> {
    RESOLVER_POOL.get_or_init(|| {
        let resolver: Arc<ResolverFn> =
            Arc::new(|host, port| (host, port).to_socket_addrs().map(|addrs| addrs.collect()));
        ResolverPool::new(PROBE_RESOLVER_WORKERS, resolver, Arc::new(|| {})).ok()
    })
}

fn connect_before_deadline(
    addrs: &[SocketAddr],
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
    mut connect: impl FnMut(&SocketAddr, Duration) -> bool,
) -> Result<(), ProbeFailure> {
    for addr in addrs {
        let remaining = deadline.saturating_duration_since(now());
        if remaining.is_zero() {
            return Err(ProbeFailure::Deadline);
        }
        if connect(addr, remaining) {
            return if now() < deadline {
                Ok(())
            } else {
                Err(ProbeFailure::Deadline)
            };
        }
    }
    if now() >= deadline {
        Err(ProbeFailure::Deadline)
    } else {
        Err(ProbeFailure::ConnectFailed)
    }
}

/// Most idle connections a kept agent holds (ureq's own limit for all hosts).
const KEPT_IDLE_CONNECTIONS: usize = 100;

thread_local! {
    static DIALS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many model connections this thread has set out to open. ureq resolves
/// only for a new connection, so a request that leaves the number unchanged
/// went over a kept one.
pub(crate) fn dials_on_this_thread() -> u64 {
    DIALS.with(std::cell::Cell::get)
}

/// Resolve a `host:port` net location for a model connection.
pub(crate) fn resolve(netloc: &str) -> io::Result<Vec<SocketAddr>> {
    DIALS.with(|dials| dials.set(dials.get() + 1));
    if let Some((host, port)) = netloc.rsplit_once(':')
        && let Ok(port) = port.parse::<u16>()
        && let Some(addrs) = static_localhost(host, port)
    {
        return Ok(addrs);
    }
    #[cfg(test)]
    {
        if let Some((host, port)) = netloc.rsplit_once(':')
            && crate::test_support::provider_origins::is_test_host(host)
            && let Ok(port) = port.parse::<u16>()
        {
            return Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))]);
        }
    }
    netloc.to_socket_addrs().map(|iter| iter.collect())
}

/// ureq resolver for model agents (static `localhost`, system resolver
/// otherwise; test hosts in test builds).
pub(crate) fn resolver() -> impl ureq::Resolver + 'static {
    resolve as fn(&str) -> io::Result<Vec<SocketAddr>>
}

// ---------------------------------------------------------------------------
// Loopback-only destinations (0614 D3: commit-msg hook intent drafting)
// ---------------------------------------------------------------------------

/// Why a destination is not usable by a loopback-only caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoopbackRefusal {
    /// `LEDGERFUL_NO_NETWORK` is truthy.
    Offline,
    /// The URL does not name a verified loopback host (or is malformed or
    /// carries userinfo).
    NotLoopback,
    /// The host is loopback but the scheme is not plain `http`.
    NotPlainHttp,
}

/// True when `host` is a verified loopback host: an IPv4 literal in
/// `127.0.0.0/8`, the IPv6 literal `::1`, or the name `localhost`
/// (ASCII case-insensitive, no trailing dot). IPv4-mapped IPv6
/// (`::ffff:127.0.0.1`), `localhost.` and every other name are not.
pub(crate) fn classify_loopback_host(host: &url::Host<&str>) -> bool {
    match host {
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => *ip == std::net::Ipv6Addr::LOCALHOST,
        url::Host::Domain(name) => name.eq_ignore_ascii_case("localhost"),
    }
}

/// Parse `url` and accept it only as a plain `http://` URL without userinfo
/// whose host passes [`classify_loopback_host`]. A loopback host with any
/// other scheme (including `https`) is [`LoopbackRefusal::NotPlainHttp`]:
/// TLS to this machine adds no protection, and ureq's TLS handshake cannot be
/// held to the caller's single absolute deadline. Never resolves a name.
pub(crate) fn verified_loopback_url(url: &str) -> Result<url::Url, LoopbackRefusal> {
    let parsed = url::Url::parse(url.trim()).map_err(|_| LoopbackRefusal::NotLoopback)?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(LoopbackRefusal::NotLoopback);
    }
    match parsed.host() {
        Some(host) if classify_loopback_host(&host) => {}
        _ => return Err(LoopbackRefusal::NotLoopback),
    }
    if parsed.scheme() != "http" {
        return Err(LoopbackRefusal::NotPlainHttp);
    }
    Ok(parsed)
}

/// Static resolver for loopback-only agents. A loopback IP literal resolves to
/// itself; `localhost` resolves to `127.0.0.1` then `[::1]`; anything else is
/// an error. The system resolver is never called, so no DNS lookup happens.
pub(crate) fn loopback_resolve(netloc: &str) -> io::Result<Vec<SocketAddr>> {
    let not_loopback =
        || io::Error::new(io::ErrorKind::InvalidInput, "not a loopback host (no DNS)");
    let (host, port) = netloc.rsplit_once(':').ok_or_else(not_loopback)?;
    let port: u16 = port.parse().map_err(|_| not_loopback())?;
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(vec![
            SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port)),
            SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port)),
        ]);
    }
    let literal = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    match literal.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) if ip.is_loopback() => Ok(vec![SocketAddr::from((ip, port))]),
        Ok(std::net::IpAddr::V6(ip)) if ip == std::net::Ipv6Addr::LOCALHOST => {
            Ok(vec![SocketAddr::from((ip, port))])
        }
        _ => Err(not_loopback()),
    }
}

/// ureq resolver for loopback-only agents ([`loopback_resolve`]).
pub(crate) fn loopback_resolver() -> impl ureq::Resolver + 'static {
    loopback_resolve as fn(&str) -> io::Result<Vec<SocketAddr>>
}

/// A destination that passed [`authorize_loopback`]. Private field: the only
/// way to get a loopback deadline agent.
#[derive(Debug)]
pub(crate) struct AuthorizedLoopback {
    _private: (),
}

/// Gate a loopback-only destination: offline flag first, then loopback
/// classification (plain `http` only). No DNS, no TCP.
pub(crate) fn authorize_loopback(url: &str) -> Result<AuthorizedLoopback, LoopbackRefusal> {
    if check_offline().is_err() {
        return Err(LoopbackRefusal::Offline);
    }
    verified_loopback_url(url)?;
    Ok(AuthorizedLoopback { _private: () })
}

/// Longest wait for a loopback connection. A local server that listens answers
/// at once; Windows takes about 2 s to report that nothing listens.
pub(crate) const LOOPBACK_CONNECT_LIMIT: Duration = Duration::from_millis(300);

impl AuthorizedLoopback {
    /// Single-use agent bounded by one absolute deadline: static loopback
    /// resolver, no redirects, no proxy, `remaining` as the overall timeout,
    /// and at most [`LOOPBACK_CONNECT_LIMIT`] of it to connect (ureq's 30 s
    /// default connect timeout would otherwise override the overall deadline
    /// for connect). For plain http, ureq sets the socket write timeout from
    /// that deadline at connect and re-derives read timeouts from it for
    /// headers and body; callers keep the request small enough to fit the
    /// socket send buffer, so a peer that never reads cannot block the write.
    pub(crate) fn loopback_deadline_agent(&self, remaining: Duration) -> ureq::Agent {
        ureq::AgentBuilder::new()
            .resolver(loopback_resolver())
            .redirects(0)
            .try_proxy_from_env(false)
            .timeout_connect(remaining.min(LOOPBACK_CONNECT_LIMIT))
            .timeout(remaining)
            .build()
    }
}

#[cfg(test)]
mod probe_deadline_tests {
    use super::*;
    use crate::test_support::log_capture::capture_thread;
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    const REMOTE_HOST: &str = "remote-readiness.invalid";
    const REMOTE_PORT: u16 = 8443;
    const PROBE_BUDGET: Duration = Duration::from_secs(60);

    fn remote_target() -> AuthorizedTarget {
        AuthorizedTarget {
            host: url::Host::Domain(REMOTE_HOST.into()),
            port: REMOTE_PORT,
            origin: format!("https://{REMOTE_HOST}:{REMOTE_PORT}"),
            label: "fixture".into(),
        }
    }

    fn probe_test_pool(resolver: Arc<ResolverFn>) -> ResolverPool {
        ResolverPool::new(1, resolver, Arc::new(|| {})).unwrap()
    }

    fn assert_probe_trace(logs: &str, target: &AuthorizedTarget, reason: Option<&str>) {
        let mut events = logs.lines().filter(|line| line.contains("model probe"));
        let event = events.next().expect("missing model probe trace");
        assert!(events.next().is_none(), "{logs}");
        assert!(
            event.contains(&format!("origin={}", target.origin)),
            "{logs}"
        );
        assert!(
            event.contains(&format!("reachable={}", reason.is_none())),
            "{logs}"
        );
        match reason {
            Some(reason) => assert!(event.contains(&format!(r#"reason="{reason}""#)), "{logs}"),
            None => assert!(!event.contains("reason="), "{logs}"),
        }
    }

    fn wait_until(mut predicate: impl FnMut() -> bool) {
        let limit = Instant::now() + Duration::from_secs(5);
        while !predicate() {
            assert!(
                Instant::now() < limit,
                "fixture did not reach expected state"
            );
            std::thread::yield_now();
        }
    }

    #[test]
    fn static_addresses_preserve_order_and_test_override() {
        let expected = vec![
            SocketAddr::from(([127, 0, 0, 1], 1234)),
            SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 1234)),
        ];
        assert_eq!(static_probe_host("LOCALHOST", 1234), Some(expected));
        assert_eq!(static_probe_host("example.invalid", 1234), None);
    }

    #[test]
    #[serial_test::serial(env)]
    fn registered_test_host_is_resolved_before_pool_dispatch() {
        let _origins = crate::test_support::provider_origins::TestProviderOrigins::new()
            .with_test_resolver("model.test");
        assert_eq!(
            static_probe_host("model.test", 777),
            Some(vec![SocketAddr::from(([127, 0, 0, 1], 777))])
        );
    }

    #[test]
    fn one_deadline_is_shared_across_addresses_and_zero_budget_skips_connect() {
        let base = Instant::now();
        let deadline = base + Duration::from_millis(100);
        let now = Cell::new(base);
        let calls = Cell::new(0);
        let addresses = [
            SocketAddr::from(([127, 0, 0, 1], 1)),
            SocketAddr::from(([127, 0, 0, 1], 2)),
        ];
        let result = connect_before_deadline(
            &addresses,
            deadline,
            || now.get(),
            |_, remaining| {
                let n = calls.get();
                calls.set(n + 1);
                if n == 0 {
                    assert_eq!(remaining, Duration::from_millis(100));
                    now.set(base + Duration::from_millis(80));
                    false
                } else {
                    assert_eq!(remaining, Duration::from_millis(20));
                    now.set(deadline);
                    true
                }
            },
        );
        assert_eq!(result, Err(ProbeFailure::Deadline));
        assert_eq!(calls.get(), 2);
        assert_eq!(
            connect_before_deadline(
                &addresses,
                base,
                || base,
                |_, _| panic!("expired probe connected")
            ),
            Err(ProbeFailure::Deadline)
        );
    }

    #[test]
    fn cold_resolver_pool_contender_returns_before_initialization_finishes() {
        let cell = ResolverPoolCell::new();
        let cell = &cell;
        std::thread::scope(|scope| {
            let (started_tx, started_rx) = mpsc::channel();
            // The sender drops before the scope joins if an assertion unwinds.
            let (release_tx, release_rx) = mpsc::channel();
            let initializer = scope.spawn(move || {
                cell.get_or_init(|| {
                    started_tx.send(()).unwrap();
                    release_rx.recv().ok()?;
                    Some(ResolverPool { workers: vec![] })
                })
            });
            started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

            let (result_tx, result_rx) = mpsc::channel();
            scope.spawn(move || {
                let result = cell.get_or_init(|| panic!("contender initialized the pool"));
                let _ = result_tx.send(result.map(|_| ()));
            });
            assert_eq!(
                result_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                Err(ProbeFailure::ResolverUnavailable)
            );

            release_tx.send(()).unwrap();
            let published = initializer.join().unwrap().unwrap();
            let cached = cell
                .get_or_init(|| panic!("initialized pool was replaced"))
                .unwrap();
            assert!(std::ptr::eq(published, cached));
        });
    }

    #[test]
    fn panicking_resolver_pool_initializer_releases_ownership() {
        let cell = ResolverPoolCell::new();
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = cell.get_or_init(|| panic!("fixture initializer failure"));
        }));
        assert!(failed.is_err());
        assert!(
            cell.get_or_init(|| Some(ResolverPool { workers: vec![] }))
                .is_ok()
        );
    }

    #[test]
    fn remote_probe_shares_one_budget_across_dns_and_tcp() {
        let target = remote_target();
        let addresses = [
            SocketAddr::from(([192, 0, 2, 1], REMOTE_PORT)),
            SocketAddr::from(([192, 0, 2, 2], REMOTE_PORT)),
        ];
        let expected_attempts = [
            (addresses[0], Duration::from_secs(25)),
            (addresses[1], Duration::from_secs(15)),
        ];
        for (dns_seconds, connects, expected_attempts, reason) in [
            (35, true, expected_attempts.as_slice(), None),
            (
                35,
                false,
                expected_attempts.as_slice(),
                Some("connect-failed"),
            ),
            (60, false, &[], Some("deadline")),
        ] {
            let base = Instant::now();
            // The resolver publishes elapsed time before it replies to the caller.
            let elapsed = Arc::new(AtomicUsize::new(0));
            let dns_elapsed = Arc::clone(&elapsed);
            let pool = ResolverPoolCell::new();
            let mut attempts = Vec::new();
            let (reachable, logs) = capture_thread(|| {
                target.probe_using(
                    PROBE_BUDGET,
                    || {
                        pool.get_or_init(|| {
                            Some(probe_test_pool(Arc::new(move |host, port| {
                                assert_eq!((host, port), (REMOTE_HOST, REMOTE_PORT));
                                dns_elapsed.store(dns_seconds, Ordering::Relaxed);
                                Ok(addresses.to_vec())
                            })))
                        })
                    },
                    || base + Duration::from_secs(elapsed.load(Ordering::Relaxed) as u64),
                    |addr, remaining| {
                        attempts.push((*addr, remaining));
                        elapsed.fetch_add(10, Ordering::Relaxed);
                        connects && *addr == addresses[1]
                    },
                )
            });
            assert_eq!(reachable, reason.is_none(), "{logs}");
            assert_eq!(attempts.as_slice(), expected_attempts);
            assert_probe_trace(&logs, &target, reason);
        }
    }

    #[test]
    fn remote_probe_logs_distinct_resolver_failures() {
        let target = remote_target();
        let check = |cell: &ResolverPoolCell, reason| {
            let (reachable, logs) = capture_thread(|| {
                target.probe_using(
                    PROBE_BUDGET,
                    || cell.get_or_init(|| panic!("cached resolver pool was replaced")),
                    Instant::now,
                    |_, _| panic!("probe connected after resolver failure"),
                )
            });
            assert!(!reachable, "{logs}");
            assert_probe_trace(&logs, &target, Some(reason));
            assert!(!logs.contains("fixture resolver detail"), "{logs}");
        };

        let unavailable = ResolverPoolCell::new();
        let attempted = Cell::new(false);
        assert!(matches!(
            unavailable.get_or_init(|| {
                attempted.set(true);
                None
            }),
            Err(ProbeFailure::ResolverUnavailable)
        ));
        assert!(attempted.get());
        check(&unavailable, "resolver-unavailable");

        let cell = ResolverPoolCell::new();
        let pool = cell
            .get_or_init(|| {
                Some(probe_test_pool(Arc::new(|_, _| {
                    Err(io::Error::other("fixture resolver detail"))
                })))
            })
            .unwrap();
        check(&cell, "resolution-failed");

        // Hold the only reservation to exercise production saturation reporting.
        let worker = &pool.workers[0];
        assert!(!worker.reserved.swap(true, Ordering::AcqRel));
        let _reservation = Reservation(Arc::clone(&worker.reserved));
        check(&cell, "resolver-saturated");
    }

    #[test]
    fn queued_expired_job_never_calls_resolver() {
        let (start_release, start_rx) = mpsc::channel::<()>();
        let start_rx = Arc::new(Mutex::new(start_rx));
        let worker_start_rx = Arc::clone(&start_rx);
        let calls = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&calls);
        let pool = Arc::new(
            ResolverPool::new(
                1,
                Arc::new(move |_, _| {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok(Vec::new())
                }),
                Arc::new(move || {
                    let _ = worker_start_rx.lock().unwrap().recv();
                }),
            )
            .unwrap(),
        );
        let worker_pool = Arc::clone(&pool);
        let job = std::thread::spawn(move || {
            worker_pool.resolve(
                "test.invalid",
                7,
                Instant::now() + Duration::from_millis(100),
            )
        });
        wait_until(|| pool.workers[0].reserved.load(Ordering::Acquire));
        assert_eq!(job.join().unwrap(), Err(ProbeFailure::Deadline));
        drop(start_release);
        wait_until(|| !pool.workers[0].reserved.load(Ordering::Acquire));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn saturation_is_bounded_late_results_discarded_and_slots_recover() {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let calls = Arc::new(AtomicUsize::new(0));
        let resolver_calls = Arc::clone(&calls);
        let resolver_release = Arc::clone(&release_rx);
        let pool = Arc::new(
            ResolverPool::new(
                2,
                Arc::new(move |_, port| {
                    resolver_calls.fetch_add(1, Ordering::SeqCst);
                    started_tx.send(()).unwrap();
                    resolver_release.lock().unwrap().recv().unwrap();
                    Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))])
                }),
                Arc::new(|| {}),
            )
            .unwrap(),
        );
        let mut jobs = Vec::new();
        for _ in 0..2 {
            let pool = Arc::clone(&pool);
            jobs.push(std::thread::spawn(move || {
                pool.resolve("test.invalid", 99, Instant::now() + Duration::from_secs(2))
            }));
            started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        for _ in 0..100 {
            assert_eq!(
                pool.resolve("test.invalid", 99, Instant::now() + Duration::from_secs(1)),
                Err(ProbeFailure::ResolverSaturated)
            );
        }
        for job in jobs {
            assert_eq!(job.join().unwrap(), Err(ProbeFailure::Deadline));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        release_tx.send(()).unwrap();
        release_tx.send(()).unwrap();
        wait_until(|| {
            pool.workers
                .iter()
                .all(|w| !w.reserved.load(Ordering::Acquire))
        });
        release_tx.send(()).unwrap();
        assert_eq!(
            pool.resolve("test.invalid", 99, Instant::now() + Duration::from_secs(5)),
            Ok(vec![SocketAddr::from(([127, 0, 0, 1], 99))])
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn resolver_failure_is_distinct() {
        let pool = ResolverPool::new(
            1,
            Arc::new(|_, _| Err(io::Error::other("fixture"))),
            Arc::new(|| {}),
        )
        .unwrap();
        assert_eq!(
            pool.resolve("test.invalid", 99, Instant::now() + Duration::from_secs(5)),
            Err(ProbeFailure::ResolutionFailed)
        );
    }

    #[test]
    fn empty_resolver_result_is_resolution_failure() {
        let pool = ResolverPool::new(1, Arc::new(|_, _| Ok(Vec::new())), Arc::new(|| {})).unwrap();
        assert_eq!(
            pool.resolve("test.invalid", 99, Instant::now() + Duration::from_secs(5)),
            Err(ProbeFailure::ResolutionFailed)
        );
    }

    #[test]
    fn disconnected_worker_releases_queued_reservation() {
        let (start_release, start_rx) = mpsc::channel::<()>();
        let start_rx = Arc::new(Mutex::new(start_rx));
        let worker_start_rx = Arc::clone(&start_rx);
        let pool = Arc::new(
            ResolverPool::new(
                1,
                Arc::new(|_, _| panic!("resolver must not be reached")),
                Arc::new(move || {
                    let _ = worker_start_rx.lock().unwrap().recv();
                    panic!("fixture worker failure");
                }),
            )
            .unwrap(),
        );
        let worker_pool = Arc::clone(&pool);
        let job = std::thread::spawn(move || {
            worker_pool.resolve("test.invalid", 7, Instant::now() + Duration::from_secs(5))
        });
        wait_until(|| pool.workers[0].reserved.load(Ordering::Acquire));
        drop(start_release);
        assert_eq!(job.join().unwrap(), Err(ProbeFailure::ResolverUnavailable));
        wait_until(|| !pool.workers[0].reserved.load(Ordering::Acquire));
        assert_eq!(
            pool.resolve("test.invalid", 7, Instant::now() + Duration::from_secs(1)),
            Err(ProbeFailure::ResolverUnavailable)
        );
    }

    #[test]
    fn native_loopback_probe_succeeds() {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let target = AuthorizedTarget {
            host: url::Host::Ipv4(std::net::Ipv4Addr::LOCALHOST),
            port: listener.local_addr().unwrap().port(),
            origin: "http://127.0.0.1".into(),
            label: "fixture".into(),
        };
        assert!(target.probe(Duration::from_secs(2)));
    }
}
