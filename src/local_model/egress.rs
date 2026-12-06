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
//! Loopback-only callers (the commit-msg hook's intent drafter, 0614 D3) use
//! [`authorize_loopback`] instead: offline flag, then a verified loopback URL,
//! then one agent with a static loopback resolver (no DNS), no redirects, no
//! proxy and a single absolute deadline.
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

impl AuthorizedLoopback {
    /// Single-use agent bounded by one absolute deadline: static loopback
    /// resolver, no redirects, no proxy, and `remaining` as both the connect
    /// timeout (ureq's 30 s default connect timeout would otherwise override
    /// the overall deadline for connect) and the overall timeout. For plain
    /// http, ureq sets the socket write timeout from that deadline at connect
    /// and re-derives read timeouts from it for headers and body; callers keep
    /// the request small enough to fit the socket send buffer, so a peer that
    /// never reads cannot block the write.
    pub(crate) fn loopback_deadline_agent(&self, remaining: Duration) -> ureq::Agent {
        ureq::AgentBuilder::new()
            .resolver(loopback_resolver())
            .redirects(0)
            .try_proxy_from_env(false)
            .timeout_connect(remaining)
            .timeout(remaining)
            .build()
    }
}
