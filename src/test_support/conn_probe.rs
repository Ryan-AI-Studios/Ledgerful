//! Connection-observing loopback listener (0614 §3.0).
//!
//! Counts every accepted TCP connection (not only well-formed HTTP requests),
//! so "zero network" assertions observe connection attempts, including bare
//! TCP reachability probes that never send a byte.
//!
//! The integration-test copy lives at `tests/integration/common/conn_probe.rs`.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Body that satisfies every model response parser used by Ledgerful:
/// OpenAI-compatible `choices`, Ollama-native `message`, Gemini `candidates`,
/// embeddings `data`, and rerank `results` (which reverses a 2-chunk order).
pub(crate) const UNIVERSAL_MODEL_BODY: &str = r#"{"choices":[{"message":{"content":"probe-ok"},"finish_reason":"stop"}],"message":{"role":"assistant","content":"probe-ok"},"done_reason":"stop","candidates":[{"content":{"parts":[{"text":"probe-ok"}]}}],"data":[{"embedding":[0.25,0.5,0.75]}],"results":[{"index":1,"relevance_score":0.99},{"index":0,"relevance_score":0.01}]}"#;

/// A port of `127.0.0.1` on which nothing listens and which no other process
/// can take there while this value lives: the client end of an open connection.
pub(crate) struct ClosedPort {
    held: TcpStream,
    _listener: TcpListener,
}

impl ClosedPort {
    pub(crate) fn reserve() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback listener");
        let addr = listener.local_addr().expect("listener address");
        Self {
            held: TcpStream::connect(addr).expect("connect to own listener"),
            _listener: listener,
        }
    }

    pub(crate) fn port(&self) -> u16 {
        self.held.local_addr().expect("held address").port()
    }
}

struct Shared {
    /// Peer address of every accepted connection, in accept order.
    peers: Mutex<Vec<SocketAddr>>,
    /// Accept-order indices of the observer's own sentinel connections.
    sentinels: Mutex<Vec<usize>>,
    stop: AtomicBool,
    requests: Mutex<Vec<String>>,
    bodies: Mutex<Vec<String>>,
    /// Accept instant and observed peer-close instant of every accepted
    /// connection, in accept order (same indices as `peers`).
    timings: Mutex<Vec<(Instant, Option<Instant>)>>,
    reply: Reply,
}

/// What the listener does after reading a request.
enum Reply {
    /// Close without answering.
    Close,
    /// Write these bytes, then close.
    Bytes(Vec<u8>),
    /// Never answer; hold the connection until the peer closes it.
    Hold,
    /// Never read and never answer; keep the connection open until the
    /// probe is dropped (a peer that does not consume the request).
    Deaf,
    /// Write `head` at once, then `body` one byte per `every`, then hold.
    Dribble {
        head: Vec<u8>,
        body: Vec<u8>,
        every: Duration,
    },
}

/// Longest a held connection is kept open waiting for the peer to close.
const HOLD_MAX: Duration = Duration::from_secs(30);

pub(crate) struct ConnProbe {
    addr: SocketAddr,
    shared: Arc<Shared>,
    handle: Option<JoinHandle<()>>,
    /// Held only by [`ConnProbe::stalled`] (no accept worker).
    _stalled_listener: Option<TcpListener>,
}

impl ConnProbe {
    /// Listener that answers every request with `200` and `body` (JSON).
    pub(crate) fn serve(body: &str) -> Self {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        Self::spawn(Reply::Bytes(response.into_bytes()))
    }

    /// Listener that answers every request with exactly `response` (a full
    /// HTTP response, e.g. a redirect), then closes.
    pub(crate) fn serve_raw(response: &str) -> Self {
        Self::spawn(Reply::Bytes(response.as_bytes().to_vec()))
    }

    /// Listener that reads each request and never answers, holding the
    /// connection until the client closes it (see [`ConnProbe::peer_close_delays`]).
    pub(crate) fn hold() -> Self {
        Self::spawn(Reply::Hold)
    }

    /// Listener that accepts and then never reads or answers.
    pub(crate) fn deaf() -> Self {
        Self::spawn(Reply::Deaf)
    }

    /// Listener that answers `200` with a `Content-Length` of `body.len()`
    /// right away, then sends `body` one byte per `every`.
    pub(crate) fn dribble(body: &str, every: Duration) -> Self {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        Self::spawn(Reply::Dribble {
            head: head.into_bytes(),
            body: body.as_bytes().to_vec(),
            every,
        })
    }

    /// Listener answering with [`UNIVERSAL_MODEL_BODY`].
    pub(crate) fn serve_model() -> Self {
        Self::serve(UNIVERSAL_MODEL_BODY)
    }

    fn spawn(reply: Reply) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback probe");
        let addr = listener.local_addr().expect("probe local addr");
        listener
            .set_nonblocking(true)
            .expect("probe listener nonblocking");
        let shared = Arc::new(Shared {
            peers: Mutex::new(Vec::new()),
            sentinels: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
            requests: Mutex::new(Vec::new()),
            bodies: Mutex::new(Vec::new()),
            timings: Mutex::new(Vec::new()),
            reply,
        });
        let loop_shared = Arc::clone(&shared);
        let handle = std::thread::spawn(move || accept_loop(listener, loop_shared));
        Self {
            addr,
            shared,
            handle: Some(handle),
            _stalled_listener: None,
        }
    }

    /// Observer-failure fixture: a bound listener whose accept worker never
    /// runs, so queued connections are never drained.
    pub(crate) fn stalled() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback probe");
        let addr = listener.local_addr().expect("probe local addr");
        let shared = Arc::new(Shared {
            peers: Mutex::new(Vec::new()),
            sentinels: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
            requests: Mutex::new(Vec::new()),
            bodies: Mutex::new(Vec::new()),
            timings: Mutex::new(Vec::new()),
            reply: Reply::Close,
        });
        Self {
            addr,
            shared,
            handle: None,
            _stalled_listener: Some(listener),
        }
    }

    pub(crate) fn port(&self) -> u16 {
        self.addr.port()
    }

    /// `http://127.0.0.1:<port>`
    pub(crate) fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Client connections accepted so far (the observer's own sentinels
    /// excluded). Panics if the backlog cannot be shown drained: see
    /// [`ConnProbe::settle`].
    pub(crate) fn accepts(&self) -> usize {
        self.settle()
    }

    /// Captured request heads (request line + headers), in arrival order.
    /// Bare TCP reachability probes send no bytes and are not recorded.
    /// The bodies, in the order the requests arrived.
    pub(crate) fn bodies(&self) -> Vec<String> {
        self.requests();
        self.shared
            .bodies
            .lock()
            .map(|b| b.clone())
            .unwrap_or_default()
    }

    pub(crate) fn requests(&self) -> Vec<String> {
        let expected = self.settle();
        let deadline = Instant::now() + Duration::from_secs(2);
        // Handler threads record asynchronously; wait until every accepted
        // connection that sent bytes has been recorded or the bound elapses.
        loop {
            let got = self
                .shared
                .requests
                .lock()
                .map(|r| r.clone())
                .unwrap_or_default();
            if got.len() >= expected || Instant::now() > deadline {
                return got;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// For every client connection (sentinels excluded), in accept order: the
    /// time from accept until this listener observed the client close it, or
    /// `None` if it had not closed within `wait` of this call. Only the
    /// holding modes ([`ConnProbe::hold`], [`ConnProbe::dribble`]) observe
    /// closes.
    pub(crate) fn peer_close_delays(&self, wait: Duration) -> Vec<Option<Duration>> {
        self.settle();
        let deadline = Instant::now() + wait;
        loop {
            let sentinels = self
                .shared
                .sentinels
                .lock()
                .map(|s| s.clone())
                .unwrap_or_default();
            let timings = self
                .shared
                .timings
                .lock()
                .map(|t| t.clone())
                .unwrap_or_default();
            let delays: Vec<Option<Duration>> = timings
                .iter()
                .enumerate()
                .filter(|(i, _)| !sentinels.contains(i))
                .map(|(_, (accepted, closed))| closed.map(|c| c.duration_since(*accepted)))
                .collect();
            if delays.iter().all(Option::is_some) || Instant::now() >= deadline {
                return delays;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Proves the accept worker drained every connection queued before this
    /// call: opens a sentinel connection and waits until the worker accepts
    /// it (the listen backlog is FIFO, so every earlier connection was
    /// accepted first). Panics when the sentinel is not observed in time, so
    /// a stalled worker can never report an unconfirmed zero. Returns the
    /// non-sentinel accept count.
    fn settle(&self) -> usize {
        // Index-based identity: only an accept recorded after this snapshot can
        // be the sentinel, so a reused ephemeral port of an earlier, closed
        // client connection is never mistaken for it.
        let before = self.shared.peers.lock().map(|p| p.len()).unwrap_or(0);
        let sentinel = TcpStream::connect_timeout(&self.addr, Duration::from_secs(2))
            .unwrap_or_else(|e| {
                panic!("ConnProbe sentinel could not connect to {}: {e}", self.addr)
            });
        let sentinel_addr = sentinel
            .local_addr()
            .unwrap_or_else(|e| panic!("ConnProbe sentinel local addr: {e}"));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let peers = self
                .shared
                .peers
                .lock()
                .map(|p| p.clone())
                .unwrap_or_default();
            if let Some(offset) = peers[before.min(peers.len())..]
                .iter()
                .position(|p| *p == sentinel_addr)
            {
                let mut sentinels = self
                    .shared
                    .sentinels
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                sentinels.push(before + offset);
                return peers.len() - sentinels.len();
            }
            assert!(
                Instant::now() < deadline,
                "ConnProbe sentinel {sentinel_addr} not accepted within 5s: backlog not drained, accept count unconfirmed"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

impl Drop for ConnProbe {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn accept_loop(listener: TcpListener, shared: Arc<Shared>) {
    while !shared.stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                let index = {
                    let mut peers = shared.peers.lock().unwrap_or_else(|e| e.into_inner());
                    let mut timings = shared.timings.lock().unwrap_or_else(|e| e.into_inner());
                    peers.push(peer);
                    timings.push((Instant::now(), None));
                    peers.len() - 1
                };
                let conn_shared = Arc::clone(&shared);
                std::thread::spawn(move || handle_conn(stream, &conn_shared, index));
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(2)),
        }
    }
}

fn handle_conn(mut stream: TcpStream, shared: &Shared, index: usize) {
    if matches!(shared.reply, Reply::Deaf) {
        let started = Instant::now();
        while started.elapsed() < HOLD_MAX && !shared.stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(stream);
        return;
    }
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break None,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = find_head_end(&buf) {
                    break Some(pos);
                }
            }
        }
    };
    let Some(head_end) = head_end else {
        return;
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let content_length = head
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut body_len = buf.len().saturating_sub(head_end + 4);
    while body_len < content_length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                body_len += n;
            }
        }
    }
    if let Ok(mut bodies) = shared.bodies.lock() {
        let body = buf.get(head_end + 4..).unwrap_or_default();
        bodies.push(String::from_utf8_lossy(body).to_string());
    }
    if let Ok(mut requests) = shared.requests.lock() {
        requests.push(head);
    }
    match &shared.reply {
        Reply::Close => {}
        Reply::Bytes(response) => {
            let _ = stream.write_all(response);
            let _ = stream.flush();
        }
        Reply::Hold => hold_until_peer_close(&mut stream, shared, index),
        Reply::Deaf => {}
        Reply::Dribble { head, body, every } => {
            if stream
                .write_all(head)
                .and_then(|()| stream.flush())
                .is_err()
            {
                record_close(shared, index);
                return;
            }
            for byte in body {
                std::thread::sleep(*every);
                if shared.stop.load(Ordering::SeqCst) {
                    return;
                }
                if stream
                    .write_all(std::slice::from_ref(byte))
                    .and_then(|()| stream.flush())
                    .is_err()
                {
                    record_close(shared, index);
                    return;
                }
            }
            hold_until_peer_close(&mut stream, shared, index);
        }
    }
}

/// Keep the connection open without answering; record the instant the peer
/// closes it (EOF or reset). Gives up after [`HOLD_MAX`] or on probe drop.
fn hold_until_peer_close(stream: &mut TcpStream, shared: &Shared, index: usize) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(20)));
    let started = Instant::now();
    let mut chunk = [0u8; 1024];
    while started.elapsed() < HOLD_MAX && !shared.stop.load(Ordering::SeqCst) {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
    if started.elapsed() < HOLD_MAX && !shared.stop.load(Ordering::SeqCst) {
        record_close(shared, index);
    }
}

fn record_close(shared: &Shared, index: usize) {
    let mut timings = shared.timings.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = timings.get_mut(index)
        && entry.1.is_none()
    {
        entry.1 = Some(Instant::now());
    }
}

fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

#[cfg(test)]
mod observer_tests {
    use super::ConnProbe;

    /// Review R1 (P2, RED): an observer that cannot prove it drained its
    /// backlog must fail the assertion instead of reporting zero.
    #[test]
    #[should_panic(expected = "sentinel")]
    fn stalled_observer_panics_instead_of_reporting_zero() {
        let probe = ConnProbe::stalled();
        let _queued = std::net::TcpStream::connect(probe.addr).expect("queue a connection");
        let _ = probe.accepts();
    }

    #[test]
    fn accepts_counts_prior_connections_and_excludes_sentinels() {
        let probe = ConnProbe::serve_model();
        assert_eq!(probe.accepts(), 0);
        let _a = std::net::TcpStream::connect(probe.addr).expect("connect a");
        let _b = std::net::TcpStream::connect(probe.addr).expect("connect b");
        assert_eq!(probe.accepts(), 2);
        assert_eq!(probe.accepts(), 2, "repeat calls must not count sentinels");
    }
}
