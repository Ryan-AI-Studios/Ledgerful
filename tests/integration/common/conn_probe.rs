//! Connection-observing loopback listener (0614 §3.0).
//!
//! Counts every accepted TCP connection (not only well-formed HTTP requests),
//! so "zero network" assertions observe connection attempts, including bare
//! TCP reachability probes that never send a byte.
//!
//! Integration-test copy of `src/test_support/conn_probe.rs` (keep in sync).

#![allow(dead_code)]

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Body that satisfies every model response parser used by Ledgerful:
/// OpenAI-compatible `choices`, Ollama-native `message`, Gemini `candidates`,
/// embeddings `data`, and rerank `results` (which reverses a 2-chunk order).
pub const UNIVERSAL_MODEL_BODY: &str = r#"{"choices":[{"message":{"content":"probe-ok"},"finish_reason":"stop"}],"message":{"role":"assistant","content":"probe-ok"},"done_reason":"stop","candidates":[{"content":{"parts":[{"text":"probe-ok"}]}}],"data":[{"embedding":[0.25,0.5,0.75]}],"results":[{"index":1,"relevance_score":0.99},{"index":0,"relevance_score":0.01}]}"#;

struct Shared {
    /// Peer address of every accepted connection, in accept order.
    peers: Mutex<Vec<SocketAddr>>,
    /// Accept-order indices of the observer's own sentinel connections.
    sentinels: Mutex<Vec<usize>>,
    stop: AtomicBool,
    requests: Mutex<Vec<String>>,
    response: Option<Vec<u8>>,
}

pub struct ConnProbe {
    addr: SocketAddr,
    shared: Arc<Shared>,
    handle: Option<JoinHandle<()>>,
    /// Held only by [`ConnProbe::stalled`] (no accept worker).
    _stalled_listener: Option<TcpListener>,
}

impl ConnProbe {
    /// Listener that records requests and closes without answering.
    pub fn start() -> Self {
        Self::spawn(None)
    }

    /// Listener that answers every request with `200` and `body` (JSON).
    pub fn serve(body: &str) -> Self {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        Self::spawn(Some(response.into_bytes()))
    }

    /// Listener answering with [`UNIVERSAL_MODEL_BODY`].
    pub fn serve_model() -> Self {
        Self::serve(UNIVERSAL_MODEL_BODY)
    }

    fn spawn(response: Option<Vec<u8>>) -> Self {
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
            response,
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
    pub fn stalled() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback probe");
        let addr = listener.local_addr().expect("probe local addr");
        let shared = Arc::new(Shared {
            peers: Mutex::new(Vec::new()),
            sentinels: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
            requests: Mutex::new(Vec::new()),
            response: None,
        });
        Self {
            addr,
            shared,
            handle: None,
            _stalled_listener: Some(listener),
        }
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// `http://127.0.0.1:<port>`
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Client connections accepted so far (the observer's own sentinels
    /// excluded). Panics if the backlog cannot be shown drained: see
    /// [`ConnProbe::settle`].
    pub fn accepts(&self) -> usize {
        self.settle()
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

    /// Captured request heads (request line + headers), in arrival order.
    pub fn requests(&self) -> Vec<String> {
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
                if let Ok(mut peers) = shared.peers.lock() {
                    peers.push(peer);
                }
                let conn_shared = Arc::clone(&shared);
                std::thread::spawn(move || handle_conn(stream, &conn_shared));
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(2)),
        }
    }
}

fn handle_conn(mut stream: TcpStream, shared: &Shared) {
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
            Ok(n) => body_len += n,
        }
    }
    if let Ok(mut requests) = shared.requests.lock() {
        requests.push(head);
    }
    if let Some(response) = &shared.response {
        let _ = stream.write_all(response);
        let _ = stream.flush();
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
