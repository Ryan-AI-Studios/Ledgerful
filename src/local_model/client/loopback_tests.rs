//! 0614 PR-2 (D3): loopback-only completion for the commit-msg hook's intent
//! draft — classification, static resolver, one absolute deadline, and no
//! cloud path.

use super::complete::{DraftSkip, complete_loopback_only, verified_loopback_target};
use crate::config::model::LocalModelConfig;
use crate::local_model::client::{ChatMessage, CompletionOptions};
use crate::local_model::egress::loopback_resolve;
use crate::test_support::conn_probe::ConnProbe;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

mod env_guard {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/integration/common/env_guard.rs"
    ));
}
use env_guard::TempEnv;

fn flag_unset() -> TempEnv {
    TempEnv::remove(crate::util::network::NO_NETWORK_ENV)
}

fn config(base_url: &str) -> LocalModelConfig {
    LocalModelConfig {
        base_url: base_url.to_string(),
        generation_url: None,
        generation_model: "test-model".to_string(),
        ..LocalModelConfig::default()
    }
}

fn messages() -> Vec<ChatMessage> {
    vec![ChatMessage {
        role: "user".to_string(),
        content: "draft".to_string(),
    }]
}

/// A reply body long enough to outlast the budget when dribbled.
fn long_reply() -> String {
    format!(
        r#"{{"choices":[{{"message":{{"content":"{}"}},"finish_reason":"stop"}}]}}"#,
        "x".repeat(400)
    )
}

#[test]
fn verified_loopback_target_table() {
    for url in [
        "http://127.0.0.1:8081",
        "http://127.1.2.3:9",
        "http://[::1]:8081",
        "http://localhost:8081",
        "http://LOCALHOST:8081/v1",
    ] {
        assert!(
            verified_loopback_target(url).is_ok(),
            "{url} must be loopback"
        );
    }
    for url in [
        "http://localhost.:8081",
        "http://localhost.evil:8081",
        "http://[::ffff:127.0.0.1]:8081",
        "http://192.0.2.1:9",
        "http://0.0.0.0:8081",
        "http://user:pw@127.0.0.1:8081",
        "http://user@localhost:8081",
        "https://example.com",
        "127.0.0.1:8081",
        "",
    ] {
        assert_eq!(
            verified_loopback_target(url),
            Err(DraftSkip::NotLoopback),
            "{url:?} must not be loopback"
        );
    }
    // Loopback host, but not plain http (review round 1, P1).
    for url in [
        "https://localhost",
        "https://127.0.0.1:8081",
        "https://[::1]:8081",
        "ftp://127.0.0.1:21",
    ] {
        assert_eq!(
            verified_loopback_target(url),
            Err(DraftSkip::NotPlainHttp),
            "{url:?} must not be plain http on loopback"
        );
    }
}

#[test]
fn loopback_resolver_never_resolves_names() {
    let v4 = |port| SocketAddr::from(([127, 0, 0, 1], port));
    let v6 = |port| SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port));
    assert_eq!(loopback_resolve("127.0.0.1:80").ok(), Some(vec![v4(80)]));
    assert_eq!(
        loopback_resolve("127.1.2.3:9").ok(),
        Some(vec![SocketAddr::from(([127, 1, 2, 3], 9))])
    );
    assert_eq!(loopback_resolve("[::1]:9").ok(), Some(vec![v6(9)]));
    assert_eq!(
        loopback_resolve("LocalHost:8080").ok(),
        Some(vec![v4(8080), v6(8080)])
    );
    // Names the system resolver would answer (or ask DNS about) are errors.
    for netloc in [
        "localhost.:80",
        "localhost.localdomain:80",
        "example.com:80",
        "model.test:80",
        "[::ffff:127.0.0.1]:80",
        "192.0.2.1:9",
        "localhost",
    ] {
        assert!(
            loopback_resolve(netloc).is_err(),
            "{netloc} must not resolve"
        );
    }
    // Structural: the static resolver never reaches the system resolver.
    let src = include_str!("../egress.rs");
    let body = fn_source(src, "loopback_resolve");
    // `socket_addrs` matches the std system-resolver call without spelling the
    // token the egress pin forbids outside egress.rs.
    for banned in ["socket_addrs", "resolve_host_port", "resolver()"] {
        assert!(
            !body.contains(banned),
            "loopback_resolve must not call `{banned}`"
        );
    }
}

#[test]
#[serial_test::serial(env)]
fn complete_loopback_only_reaches_loopback_listener() {
    let _flag = flag_unset();
    let probe = ConnProbe::serve_model();
    let got = complete_loopback_only(
        &config(&probe.url()),
        &messages(),
        &CompletionOptions::default(),
        Duration::from_secs(2),
    );
    assert_eq!(got, Ok("probe-ok".to_string()));
    assert_eq!(probe.accepts(), 1, "one connection, no TCP precheck");
}

/// Windows reports a closed loopback port only after about 2 s, which is the
/// whole budget of the commit hook.
#[test]
#[serial_test::serial(env)]
fn complete_loopback_only_gives_up_soon_when_nothing_listens() {
    let _flag = flag_unset();
    // The port of an open client socket: nothing listens on it, and no other
    // process can take it during the test.
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let held = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let port = held.local_addr().unwrap().port();
    for host in ["127.0.0.1", "localhost"] {
        let started = Instant::now();
        let got = complete_loopback_only(
            &config(&format!("http://{host}:{port}")),
            &messages(),
            &CompletionOptions::default(),
            Duration::from_secs(10),
        );
        let elapsed = started.elapsed();
        let unreachable = Err(DraftSkip::ModelError(
            "local model not reachable".to_string(),
        ));
        // `localhost` has two addresses. A slow machine can use up the connect
        // limit on the first; the HTTP client then reports a plain timeout.
        assert!(
            got == unreachable || (host == "localhost" && got == Err(DraftSkip::TimedOut)),
            "{host}: {got:?}"
        );
        assert!(
            elapsed < Duration::from_millis(1500),
            "{host}: returned after {elapsed:?}"
        );
    }
}

#[test]
#[serial_test::serial(env)]
fn complete_loopback_only_no_network_zero_connections() {
    let _flag = TempEnv::set(crate::util::network::NO_NETWORK_ENV, "1");
    let probe = ConnProbe::serve_model();
    let got = complete_loopback_only(
        &config(&probe.url()),
        &messages(),
        &CompletionOptions::default(),
        Duration::from_secs(2),
    );
    assert_eq!(got, Err(DraftSkip::Offline));
    assert_eq!(probe.accepts(), 0);
}

#[test]
#[serial_test::serial(env)]
fn complete_loopback_only_not_configured() {
    let _flag = flag_unset();
    let got = complete_loopback_only(
        &config(""),
        &messages(),
        &CompletionOptions::default(),
        Duration::from_secs(2),
    );
    assert_eq!(got, Err(DraftSkip::NotConfigured));
}

/// Shared shape of the two deadline tests: one connection, `TimedOut` within
/// the budget, the client closes promptly, and nothing reconnects.
fn assert_deadline_closes(probe: &ConnProbe) {
    let budget = Duration::from_millis(500);
    let started = Instant::now();
    let got = complete_loopback_only(
        &config(&probe.url()),
        &messages(),
        &CompletionOptions::default(),
        budget,
    );
    let elapsed = started.elapsed();
    assert_eq!(got, Err(DraftSkip::TimedOut));
    assert!(
        elapsed < Duration::from_millis(800),
        "returned after {elapsed:?}"
    );
    let delays = probe.peer_close_delays(Duration::from_secs(1));
    assert_eq!(delays.len(), 1, "exactly one connection: {delays:?}");
    let delay = delays[0].unwrap_or_else(|| panic!("client never closed the connection"));
    assert!(
        delay <= Duration::from_secs(1),
        "client closed {delay:?} after accept"
    );
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(probe.accepts(), 1, "no retry, no lingering transport");
}

#[test]
#[serial_test::serial(env)]
fn complete_loopback_only_closes_on_slow_body() {
    let _flag = flag_unset();
    let probe = ConnProbe::dribble(&long_reply(), Duration::from_millis(50));
    assert_deadline_closes(&probe);
}

#[test]
#[serial_test::serial(env)]
fn complete_loopback_only_closes_on_silent_server() {
    let _flag = flag_unset();
    let probe = ConnProbe::hold();
    assert_deadline_closes(&probe);
}

#[test]
fn complete_loopback_only_has_no_cloud_path() {
    let complete_src = include_str!("complete.rs");
    let egress_src = include_str!("../egress.rs");
    let path = [
        fn_source(complete_src, "complete_loopback_only"),
        fn_source(complete_src, "loopback_draft_preflight"),
        fn_source(complete_src, "verified_loopback_target"),
        fn_source(complete_src, "send_loopback_request"),
        fn_source(complete_src, "parse_loopback_reply"),
        fn_source(complete_src, "build_endpoint_body"),
        fn_source(egress_src, "authorize_loopback"),
        fn_source(egress_src, "verified_loopback_url"),
        fn_source(egress_src, "loopback_deadline_agent"),
    ];
    for banned in [
        "complete_with_options",
        "complete_with_hard_deadline",
        "complete_with_endpoint",
        "complete_endpoint_with_first_byte",
        "send_endpoint_request(",
        "ollama_cloud_endpoint",
        "cloud_fallback_env",
        "gemini_complete",
        "has_cloud_fallback",
        "has_ollama_cloud_fallback",
        "openrouter_default_base",
        "egress::authorize(",
        "complete(",
        "thread::spawn",
        // No 503 retry, no shared string-error sender or parser (typed,
        // fixed-reason errors only).
        "sleep(",
        "loop {",
        "send_endpoint_request",
        "parse_endpoint_response",
        "apply_completion_text",
        "into_string",
    ] {
        for body in &path {
            assert!(
                !body.contains(banned),
                "loopback-only path must not reach `{banned}`:\n{body}"
            );
        }
    }
    let agent = fn_source(egress_src, "loopback_deadline_agent");
    for required in [
        ".resolver(loopback_resolver())",
        ".redirects(0)",
        ".try_proxy_from_env(false)",
        ".timeout_connect(remaining.min(LOOPBACK_CONNECT_LIMIT))",
        ".timeout(remaining)",
    ] {
        assert!(
            agent.contains(required),
            "loopback agent must set `{required}`"
        );
    }
    let main = fn_source(complete_src, "complete_loopback_only");
    assert!(main.contains("authorization: None"), "no credential");
    assert!(
        main.contains("dispatcher::with_default(&tracing::Dispatch::none()"),
        "the transport must run with logging suppressed (ureq logs the URL)"
    );
    assert!(
        !main.contains("NoSubscriber"),
        "scoped suppression uses Dispatch::none (no callsite-cache rebuild)"
    );
    assert!(
        main.contains("LOOPBACK_MAX_REQUEST_BYTES"),
        "the request size cap must be enforced before connecting"
    );
}

/// Source text of the free fn or method named `name` (syn spans; fails if absent).
fn fn_source(src: &str, name: &str) -> String {
    use syn::spanned::Spanned;
    fn find(items: &[syn::Item], name: &str) -> Option<(usize, usize)> {
        for item in items {
            match item {
                syn::Item::Fn(f) if f.sig.ident == name => {
                    let span = f.span();
                    return Some((span.start().line, span.end().line));
                }
                syn::Item::Impl(imp) => {
                    for impl_item in &imp.items {
                        if let syn::ImplItem::Fn(f) = impl_item
                            && f.sig.ident == name
                        {
                            let span = f.span();
                            return Some((span.start().line, span.end().line));
                        }
                    }
                }
                syn::Item::Mod(m) => {
                    if let Some((_, inner)) = &m.content
                        && let Some(found) = find(inner, name)
                    {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        None
    }
    let file = syn::parse_file(src).unwrap_or_else(|e| panic!("parse: {e}"));
    let (start, end) = find(&file.items, name).unwrap_or_else(|| panic!("missing fn {name}"));
    src.lines()
        .skip(start - 1)
        .take(end + 1 - start)
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------
// Review round 1 (review.codex.pr2.md)
// ---------------------------------------------------------------------------

fn big_messages(bytes: usize) -> Vec<ChatMessage> {
    vec![ChatMessage {
        role: "user".to_string(),
        content: "d".repeat(bytes),
    }]
}

/// Round 2 (P1, RED on the round-1 tree): `https://` on loopback is refused
/// before any connection; only plain http is accepted for the hook.
#[test]
#[serial_test::serial(env)]
fn complete_loopback_only_refuses_https_zero_connections() {
    let _flag = flag_unset();
    let probe = ConnProbe::serve_model();
    let got = complete_loopback_only(
        &config(&format!("https://127.0.0.1:{}", probe.port())),
        &messages(),
        &CompletionOptions::default(),
        Duration::from_secs(2),
    )
    .map_err(|skip| skip.to_string());
    assert!(
        matches!(&got, Err(reason) if reason.contains("not plain http")),
        "got {got:?}"
    );
    assert_eq!(probe.accepts(), 0, "https loopback URL was contacted");
}

/// Round 2 (P1, RED on the round-1 tree): a request too large to be sure it
/// fits the socket send buffer is refused without connecting, so a request
/// write can never block past the deadline.
#[test]
#[serial_test::serial(env)]
fn complete_loopback_only_oversized_request_zero_connections() {
    let _flag = flag_unset();
    let probe = ConnProbe::serve_model();
    let got = complete_loopback_only(
        &config(&probe.url()),
        &big_messages(64 * 1024),
        &CompletionOptions::default(),
        Duration::from_secs(2),
    );
    assert!(got.is_err(), "oversized request must be refused: {got:?}");
    assert_eq!(probe.accepts(), 0, "oversized request was sent");
}

/// Round 3 (P2, RED on the round-2 tree): the request line counts toward the
/// request size bound. An over-long query on a loopback URL is refused with
/// the fixed reason before any connection.
#[test]
#[serial_test::serial(env)]
fn complete_loopback_only_overlong_url_zero_connections() {
    let _flag = flag_unset();
    let probe = ConnProbe::serve_model();
    let url = format!("{}/?q={}", probe.url(), "a".repeat(40 * 1024));
    let got = complete_loopback_only(
        &config(&url),
        &messages(),
        &CompletionOptions::default(),
        Duration::from_secs(2),
    );
    assert_eq!(
        got.as_ref().map_err(ToString::to_string),
        Err("draft request too large".to_string()),
        "an over-long URL must be refused before connecting"
    );
    assert_eq!(probe.accepts(), 0, "over-long URL was contacted");
}

/// Round 3 (P2, RED on the round-2 tree): a URL under the URL cap and a body
/// under the body cap are still refused when request line + headers + body
/// exceed the total request bound.
#[test]
#[serial_test::serial(env)]
fn complete_loopback_only_request_line_counts_toward_cap() {
    let _flag = flag_unset();
    let probe = ConnProbe::serve_model();
    // ~1.5 KiB query (under the 2 KiB URL cap) + ~30 KiB body (under 32 KiB)
    // + the fixed header allowance is over the 32 KiB total.
    let url = format!("{}/?q={}", probe.url(), "a".repeat(1500));
    let got = complete_loopback_only(
        &config(&url),
        &big_messages(30 * 1024),
        &CompletionOptions::default(),
        Duration::from_secs(2),
    );
    assert_eq!(
        got.as_ref().map_err(ToString::to_string),
        Err("draft request too large".to_string()),
        "request line + headers + body over the bound must be refused"
    );
    assert_eq!(probe.accepts(), 0, "over-bound request was sent");
}

/// Round 2 (P1). Documentation only, not proof of the write bound: a peer
/// that accepts and never reads cannot hold the caller past the budget with a
/// request near the size cap. It passes on every tree and can be satisfied by
/// the response-read timeout. The write bound rests on the preconnect total
/// request cap (`LOOPBACK_MAX_REQUEST_BYTES`, request line + header allowance +
/// body), which keeps the whole request within the loopback socket buffers.
#[test]
#[serial_test::serial(env)]
fn complete_loopback_only_never_reading_peer_bounded() {
    let _flag = flag_unset();
    let probe = ConnProbe::deaf();
    let budget = Duration::from_millis(500);
    let started = Instant::now();
    let got = complete_loopback_only(
        &config(&probe.url()),
        &big_messages(24 * 1024),
        &CompletionOptions::default(),
        budget,
    );
    let elapsed = started.elapsed();
    assert_eq!(got, Err(DraftSkip::TimedOut));
    assert!(
        elapsed < Duration::from_millis(800),
        "returned after {elapsed:?}"
    );
    assert_eq!(probe.accepts(), 1);
}
