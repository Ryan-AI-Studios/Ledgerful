//! Model network choke point (track 0614).
//!
//! Every model HTTP agent and every model reachability probe is obtained from
//! an [`AuthorizedTarget`], which only [`authorize`] can construct. The gate
//! order is fixed: **offline → (origin, PR-3) → probe → request**. Under a
//! truthy `LEDGERFUL_NO_NETWORK`, [`authorize`] refuses before any DNS lookup
//! or TCP connect, for every destination including endpoints labelled local
//! (0614 D2).
//!
//! Names resolve through [`resolver`]: the system resolver in release builds;
//! test builds additionally map hosts registered with
//! `crate::test_support::provider_origins::TestProviderOrigins` to loopback.
//!
//! `model_egress_structurally_pinned` (client tests) fails if a model agent or
//! socket probe is built anywhere else.

use crate::local_model::cloud_policy::{MODEL_NETWORK_DISABLED_MSG, model_network_disabled_error};
use std::fmt;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::time::Duration;

/// A model destination about to be contacted.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ModelTarget<'a> {
    /// Base URL (or full URL) of the model endpoint.
    pub url: &'a str,
    /// Human label for diagnostics (e.g. "Local model server").
    pub label: &'a str,
}

/// Per-agent ureq timeouts; `None` keeps ureq's default for that phase.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ModelTimeouts {
    pub connect: Option<Duration>,
    pub read: Option<Duration>,
    pub write: Option<Duration>,
}

/// Why a model destination may not be contacted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EgressRefusal {
    /// `LEDGERFUL_NO_NETWORK` is truthy.
    NoNetwork,
}

impl EgressRefusal {
    /// The reason sentence without the error code (optional-path skips).
    pub(crate) fn reason(self) -> &'static str {
        match self {
            EgressRefusal::NoNetwork => MODEL_NETWORK_DISABLED_MSG,
        }
    }
}

impl fmt::Display for EgressRefusal {
    /// The required-call error text (`cloud_policy_forbidden: …`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EgressRefusal::NoNetwork => f.write_str(&model_network_disabled_error()),
        }
    }
}

/// A destination that passed [`authorize`]. Private fields: the only way to
/// get a model agent or a model probe.
#[derive(Debug)]
pub(crate) struct AuthorizedTarget {
    url: String,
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

/// Gate a model destination. Refuses under `LEDGERFUL_NO_NETWORK` with zero
/// DNS/TCP.
pub(crate) fn authorize(target: &ModelTarget<'_>) -> Result<AuthorizedTarget, EgressRefusal> {
    if let Err(refusal) = check_offline() {
        tracing::debug!(endpoint = %target.label, "model network refused: LEDGERFUL_NO_NETWORK");
        return Err(refusal);
    }
    Ok(AuthorizedTarget {
        url: target.url.to_string(),
        label: target.label.to_string(),
    })
}

impl AuthorizedTarget {
    /// ureq agent for this destination: the given timeouts, the model
    /// [`resolver`], no proxy from the environment, ureq default redirects.
    pub(crate) fn agent(&self, timeouts: ModelTimeouts) -> ureq::Agent {
        let mut builder = ureq::AgentBuilder::new()
            .resolver(resolver())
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
        builder.build()
    }

    /// TCP reachability probe (no HTTP): host:port parsed as
    /// `util::network::is_url_reachable` does, resolved through the model
    /// resolver, first successful connect wins.
    pub(crate) fn probe(&self, timeout: Duration) -> bool {
        #[cfg(test)]
        crate::util::network::record_probe_call();
        let (host, port) = crate::util::network::url_host_port(&self.url);
        let addrs = resolve_host_port(host, port);
        let reachable = crate::util::network::connect_any(&addrs, timeout);
        tracing::debug!(endpoint = %self.label, url = %self.url, reachable, "model probe");
        reachable
    }
}

/// Resolve `(host, port)` the way the reachability helpers always have
/// (`(host, port).to_socket_addrs()`), plus registered test hosts in tests.
fn resolve_host_port(host: &str, port: u16) -> Vec<SocketAddr> {
    #[cfg(test)]
    {
        if crate::test_support::provider_origins::is_test_host(host) {
            return vec![SocketAddr::from(([127, 0, 0, 1], port))];
        }
    }
    (host, port)
        .to_socket_addrs()
        .map(|iter| iter.collect())
        .unwrap_or_default()
}

/// Resolve a `host:port` net location for a model connection.
pub(crate) fn resolve(netloc: &str) -> io::Result<Vec<SocketAddr>> {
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

/// ureq resolver for model agents (system resolver; test hosts in test builds).
pub(crate) fn resolver() -> impl ureq::Resolver + 'static {
    resolve as fn(&str) -> io::Result<Vec<SocketAddr>>
}
