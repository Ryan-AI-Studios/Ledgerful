use crate::commands::pid::PidFile;
use crate::state::delta::{GraphDelta, GraphSnapshot};
use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use futures_util::{SinkExt, StreamExt};
use miette::{IntoDiagnostic, Result, miette};
use rand::Rng;
use std::io::Cursor;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::io::{
    self, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::RwLock;
use tokio::sync::broadcast;
use tokio::time::{interval, timeout};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{
    HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header,
};
use tracing::info;

const ARC_DIAGRAM_HTML: &str = include_str!("../../templates/arc_diagram.html");
const ARC_DIAGRAM_JS: &str = include_str!("../../templates/arc_diagram.js");
const VIZ_PROTOCOL: &str = "ledgerful-viz-v1";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REQUEST_LINE: u64 = 4096;
const D3_INTEGRITY: &str =
    "sha384-CjloA8y00+1SDAUkjs099PVfnY2KmDC2BZnws9kh8D/lX1s46w6EPhpXdqMfjK6i";

struct VizAccess {
    authority: String,
    origin: String,
    token: String,
}

impl VizAccess {
    fn new(address: SocketAddr) -> Self {
        let mut secret = [0u8; 32];
        rand::rng().fill_bytes(&mut secret);
        let authority = if address.port() == 80 {
            match address.ip() {
                IpAddr::V4(ip) => ip.to_string(),
                IpAddr::V6(ip) => format!("[{ip}]"),
            }
        } else {
            address.to_string()
        };
        Self {
            origin: format!("http://{authority}"),
            authority,
            token: hex::encode(secret),
        }
    }

    fn browser_url(&self) -> String {
        format!("{}/#session={}", self.origin, self.token)
    }

    fn allows_upgrade(&self, request: &Request) -> bool {
        let headers = request.headers();
        if request.method() != Method::GET
            || request.uri().path_and_query().map(|path| path.as_str()) != Some("/ws")
            || single_header(headers, header::HOST) != Some(self.authority.as_str())
            || single_header(headers, header::ORIGIN) != Some(self.origin.as_str())
        {
            return false;
        }
        let Some(protocols) = single_header(headers, header::SEC_WEBSOCKET_PROTOCOL) else {
            return false;
        };
        let mut protocols = protocols.split(',').map(str::trim);
        protocols.next() == Some(VIZ_PROTOCOL)
            && protocols
                .next()
                .and_then(|value| value.strip_prefix("ledgerful-auth."))
                .is_some_and(|token| token.as_bytes().ct_eq(self.token.as_bytes()).unwrap_u8() == 1)
            && protocols.next().is_none()
    }
}

fn content_security_policy() -> String {
    // A host-source with a numeric address does not cover all loopback
    // literals in CSP. Current browsers allow a same-origin WebSocket via
    // 'self'. The server independently enforces Host, Origin, and capability.
    [
        "default-src 'none'",
        &format!("script-src 'self' '{D3_INTEGRITY}'"),
        "style-src 'unsafe-inline'",
        "connect-src 'self'",
        "frame-ancestors 'none'",
        "base-uri 'none'",
        "form-action 'none'",
    ]
    .join("; ")
}

fn single_header(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    let values = headers.get_all(name);
    let mut entries = values.iter();
    let value = entries.next()?.to_str().ok()?;
    entries.next().is_none().then_some(value)
}

pub fn execute_viz_server(port: u16, bind: String, open: bool, stop: bool) -> Result<()> {
    // Resolve layout (shared state for linked worktrees) so PID/state live
    // under the correct `.ledgerful` home regardless of nested cwd.
    // Non-git → Layout::new(cwd); discover-ok + resolve-fail propagates.
    let layout = crate::commands::helpers::get_layout_or_cwd_if_not_git()?;

    if stop {
        return crate::commands::pid::stop(&layout.pid_file());
    }

    let addr = SocketAddr::new(parse_bind(&bind)?, port);

    // Write PID file so --stop can find us later. The guard removes the file
    // automatically when dropped.
    let _pid_guard = PidFile::create(layout.pid_file())?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .into_diagnostic()?;

    let result = rt.block_on(start_server(addr, open));

    // The PidFile guard removes the PID file automatically when dropped.
    result
}

fn parse_bind(bind: &str) -> Result<IpAddr> {
    if bind == "localhost" {
        return Ok(Ipv4Addr::LOCALHOST.into());
    }
    if let Ok(addr) = bind.parse::<IpAddr>()
        && addr.is_loopback()
    {
        return Ok(addr);
    }
    Err(miette!(
        "Server must bind to a loopback address (127.0.0.1 or ::1). Got: {}",
        bind
    ))
}

async fn start_server(addr: SocketAddr, open: bool) -> Result<()> {
    let listener = TcpListener::bind(addr).await.into_diagnostic()?;
    let addr = listener.local_addr().into_diagnostic()?;
    // 0154: product bind notice must survive default WARN floor (not tracing INFO).
    // Only bind-address output for viz-server (no pre-bind println).
    println!("Viz server listening on {}", addr);
    let access = Arc::new(VizAccess::new(addr));

    let snapshot = Arc::new(RwLock::new(None::<GraphSnapshot>));
    let (broadcast_tx, _broadcast_rx) = broadcast::channel::<String>(16);

    let layout = crate::commands::helpers::get_layout_or_cwd_if_not_git()?;

    // Spawn polling task
    let snapshot_clone = Arc::clone(&snapshot);
    let broadcast_tx_clone = broadcast_tx.clone();
    let layout_for_poll = layout.clone();
    tokio::spawn(async move {
        run_polling(snapshot_clone, broadcast_tx_clone, layout_for_poll).await;
    });

    // Spawn heartbeat task
    let broadcast_tx_hb = broadcast_tx.clone();
    tokio::spawn(async move {
        let mut heartbeat = interval(Duration::from_secs(30));
        loop {
            heartbeat.tick().await;
            let msg = serde_json::json!({
                "type": "heartbeat",
                "timestamp": format!("{}", chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ")),
            })
            .to_string();
            let _ = broadcast_tx_hb.send(msg);
        }
    });

    let url = access.browser_url();
    if !open {
        println!("Open this visualization session in your browser: {url}");
    } else if webbrowser::open(&url).is_err() {
        // Do not log the launcher error because it can contain its arguments.
        tracing::warn!("Could not open the visualization browser");
        println!("Open this visualization session in your browser: {url}");
    }

    let shutdown = tokio::signal::ctrl_c();
    tokio::pin!(shutdown);

    loop {
        tokio::select! {
            _ = &mut shutdown => {
                info!("Shutdown signal received");
                break;
            }
            result = listener.accept() => {
                let (stream, peer_addr) = match result {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::warn!("Accept error: {}", e);
                        continue;
                    }
                };

                let snapshot = Arc::clone(&snapshot);
                let broadcast_tx = broadcast_tx.clone();
                let access = Arc::clone(&access);

                tokio::spawn(async move {
                    handle_connection(stream, peer_addr, snapshot, broadcast_tx, access).await;
                });
            }
        }
    }

    Ok(())
}

async fn run_polling(
    snapshot: Arc<RwLock<Option<GraphSnapshot>>>,
    broadcast_tx: broadcast::Sender<String>,
    layout: Layout,
) {
    let storage = match StorageManager::init_with_layout(&layout) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("Failed to initialize storage: {}", e);
            return;
        }
    };

    let cozo = match storage.cozo() {
        Some(c) => c,
        None => {
            tracing::error!("CozoDB not initialized. Run 'index' first.");
            return;
        }
    };

    let mut last_snapshot: Option<GraphSnapshot> = None;
    let mut tick = interval(Duration::from_millis(250));

    loop {
        tick.tick().await;

        if broadcast_tx.receiver_count() == 0 {
            last_snapshot = None;
            continue;
        }

        let current = match GraphSnapshot::from_cozo(cozo) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("Failed to query graph: {}", e);
                continue;
            }
        };

        if let Some(ref last) = last_snapshot {
            let delta = last.diff(&current);
            if !delta.is_empty() {
                let msg = build_delta_message(&delta);
                let _ = broadcast_tx.send(msg);
            }
        }

        {
            let mut guard = snapshot.write().await;
            *guard = Some(current.clone());
        }
        last_snapshot = Some(current);
    }
}

fn build_delta_message(delta: &GraphDelta) -> String {
    serde_json::json!({
        "type": "delta",
        "timestamp": format!("{}", chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ")),
        "nodes": {
            "added": delta.added_nodes,
            "removed": delta.removed_nodes,
            "updated": delta.updated_nodes,
        },
        "edges": {
            "added": delta.added_edges,
            "removed": delta.removed_edges,
        }
    })
    .to_string()
}

fn build_snapshot_message(snap: &GraphSnapshot) -> String {
    let mut nodes: Vec<_> = snap.nodes.values().cloned().collect();
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    let mut edges: Vec<_> = snap.edges.iter().cloned().collect();
    edges.sort_by(|a, b| (&a.from, &a.to, &a.label).cmp(&(&b.from, &b.to, &b.label)));

    serde_json::json!({
        "type": "snapshot",
        "timestamp": format!("{}", chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ")),
        "nodes": nodes,
        "edges": edges,
    })
    .to_string()
}

#[allow(
    clippy::result_large_err,
    reason = "Tungstenite requires the handshake callback to return an unboxed HTTP response"
)]
async fn handle_connection(
    stream: TcpStream,
    peer_addr: SocketAddr,
    snapshot: Arc<RwLock<Option<GraphSnapshot>>>,
    broadcast_tx: broadcast::Sender<String>,
    access: Arc<VizAccess>,
) {
    let (reader, writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let read = {
        let mut bounded = (&mut reader).take(MAX_REQUEST_LINE);
        timeout(HANDSHAKE_TIMEOUT, bounded.read_until(b'\n', &mut line)).await
    };
    if !matches!(read, Ok(Ok(n)) if n > 0) {
        return;
    }
    match line.as_slice() {
        b"GET /ws HTTP/1.1\r\n" => {
            // Restore the request line for the typed WebSocket handshake parser.
            let stream = io::join(Cursor::new(line).chain(reader), writer);
            let callback = |request: &Request, mut response: Response| {
                if !access.allows_upgrade(request) {
                    let mut denial = ErrorResponse::new(None);
                    *denial.status_mut() = StatusCode::FORBIDDEN;
                    return Err(denial);
                }
                response.headers_mut().insert(
                    header::SEC_WEBSOCKET_PROTOCOL,
                    HeaderValue::from_static(VIZ_PROTOCOL),
                );
                Ok(response)
            };
            let upgrade = timeout(
                HANDSHAKE_TIMEOUT,
                tokio_tungstenite::accept_hdr_async(stream, callback),
            );
            if let Ok(Ok(ws)) = upgrade.await {
                info!("WebSocket client connected: {}", peer_addr);
                handle_ws_client(ws, snapshot, broadcast_tx).await;
                info!("WebSocket client disconnected: {}", peer_addr);
            }
        }
        b"GET / HTTP/1.1\r\n" | b"GET / HTTP/1.0\r\n" => {
            let _ = timeout(
                HANDSHAKE_TIMEOUT,
                serve_asset(writer, "text/html; charset=utf-8", ARC_DIAGRAM_HTML),
            )
            .await;
        }
        b"GET /arc.js HTTP/1.1\r\n" | b"GET /arc.js HTTP/1.0\r\n" => {
            let _ = timeout(
                HANDSHAKE_TIMEOUT,
                serve_asset(writer, "text/javascript; charset=utf-8", ARC_DIAGRAM_JS),
            )
            .await;
        }
        _ => {}
    }
}

async fn serve_asset(
    mut stream: impl AsyncWrite + Unpin,
    content_type: &str,
    body: &str,
) -> io::Result<()> {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
         Content-Security-Policy: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n\
         X-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nConnection: close\r\n\r\n{body}",
        body.len(),
        content_security_policy()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

async fn handle_ws_client(
    mut ws: tokio_tungstenite::WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
    snapshot: Arc<RwLock<Option<GraphSnapshot>>>,
    broadcast_tx: broadcast::Sender<String>,
) {
    let snap = {
        let guard = snapshot.read().await;
        guard.clone()
    };

    if let Some(snap) = snap {
        let msg = build_snapshot_message(&snap);
        if ws
            .send(tokio_tungstenite::tungstenite::Message::Text(msg.into()))
            .await
            .is_err()
        {
            return;
        }
    }

    let mut rx = broadcast_tx.subscribe();
    loop {
        tokio::select! {
            msg = rx.recv() => {
                match msg {
                    Ok(text) => {
                        if ws.send(tokio_tungstenite::tungstenite::Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            ws_msg = ws.next() => {
                match ws_msg {
                    Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))) => break,
                    Some(Ok(tokio_tungstenite::tungstenite::Message::Ping(data))) => {
                        let _ = ws.send(tokio_tungstenite::tungstenite::Message::Pong(data)).await;
                    }
                    Some(Err(_)) => break,
                    None => break,
                    _ => {}
                }
            }
        }
    }

    let _ = ws.close(None).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_loopback_allowed() {
        assert!(parse_bind("127.0.0.1").is_ok());
        assert!(parse_bind("::1").is_ok());
        assert_eq!(
            parse_bind("localhost").unwrap(),
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        );
    }

    #[test]
    fn test_non_loopback_rejected() {
        assert!(parse_bind("0.0.0.0").is_err());
        assert!(parse_bind("192.168.1.1").is_err());
        assert!(parse_bind("::").is_err());
        assert!(parse_bind("10.0.0.1").is_err());
    }

    fn authorized_request(access: &VizAccess) -> Request {
        Request::builder()
            .uri("/ws")
            .header(header::HOST, &access.authority)
            .header(header::ORIGIN, &access.origin)
            .header(
                header::SEC_WEBSOCKET_PROTOCOL,
                format!("{VIZ_PROTOCOL}, ledgerful-auth.{}", access.token),
            )
            .body(())
            .unwrap()
    }

    #[test]
    fn websocket_authorization_requires_a_single_origin_host_and_session() {
        let access = VizAccess::new("127.0.0.1:9000".parse().unwrap());
        assert!(access.allows_upgrade(&authorized_request(&access)));
        for name in [header::ORIGIN, header::HOST, header::SEC_WEBSOCKET_PROTOCOL] {
            let mut missing = authorized_request(&access);
            missing.headers_mut().remove(&name);
            assert!(!access.allows_upgrade(&missing));

            let mut duplicated = authorized_request(&access);
            let value = duplicated.headers()[&name].clone();
            duplicated.headers_mut().append(name, value);
            assert!(!access.allows_upgrade(&duplicated));
        }

        let mut wrong_origin = authorized_request(&access);
        wrong_origin.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:9001"),
        );
        assert!(!access.allows_upgrade(&wrong_origin));

        let previous_session = VizAccess::new("127.0.0.1:9000".parse().unwrap());
        assert!(!access.allows_upgrade(&authorized_request(&previous_session)));
    }

    #[test]
    fn visualization_advertises_canonical_browser_authority() {
        let ipv6 = VizAccess::new("[::1]:9000".parse().unwrap());
        assert_eq!(ipv6.origin, "http://[::1]:9000");
        assert!(
            ipv6.browser_url()
                .starts_with("http://[::1]:9000/#session=")
        );
        let default_port = VizAccess::new("127.0.0.1:80".parse().unwrap());
        assert_eq!(default_port.origin, "http://127.0.0.1");
        assert!(default_port.allows_upgrade(&authorized_request(&default_port)));
        assert!(ARC_DIAGRAM_HTML.contains(D3_INTEGRITY));
    }

    #[test]
    fn csp_declares_the_exact_same_origin_connect_directive() {
        let csp = content_security_policy();
        let directives = csp.split(';').map(str::trim).collect::<Vec<_>>();
        let script = format!("script-src 'self' '{D3_INTEGRITY}'");
        assert_eq!(
            directives,
            [
                "default-src 'none'",
                script.as_str(),
                "style-src 'unsafe-inline'",
                "connect-src 'self'",
                "frame-ancestors 'none'",
                "base-uri 'none'",
                "form-action 'none'",
            ],
        );
    }
    #[tokio::test]
    async fn authorized_websocket_negotiates_public_protocol_and_receives_snapshot() {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let access = Arc::new(VizAccess::new(listener.local_addr().unwrap()));
        let server_access = Arc::clone(&access);
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            let snapshot = GraphSnapshot {
                nodes: Default::default(),
                edges: Default::default(),
            };
            let (tx, _) = broadcast::channel(4);
            handle_connection(
                stream,
                peer,
                Arc::new(RwLock::new(Some(snapshot))),
                tx,
                server_access,
            )
            .await;
        });
        let mut request = format!("ws://{}/ws", access.authority)
            .into_client_request()
            .unwrap();
        let permitted = authorized_request(&access);
        for name in [header::ORIGIN, header::SEC_WEBSOCKET_PROTOCOL] {
            request
                .headers_mut()
                .insert(name.clone(), permitted.headers()[name].clone());
        }
        let (mut ws, response) =
            timeout(HANDSHAKE_TIMEOUT, tokio_tungstenite::connect_async(request))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            response.headers()[header::SEC_WEBSOCKET_PROTOCOL],
            VIZ_PROTOCOL
        );
        let message = timeout(HANDSHAKE_TIMEOUT, ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let json: serde_json::Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
        assert_eq!(json["type"], "snapshot");
        ws.close(None).await.unwrap();
        server.await.unwrap();
    }

    #[test]
    fn test_pid_file_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        let pid_path = layout.pid_file();

        // Clean slate
        PidFile::remove(&pid_path);
        assert!(PidFile::read(&pid_path).unwrap().is_none());

        // Write and read back; the guard removes the file on drop.
        let guard = PidFile::create(pid_path.clone()).unwrap();
        let pid = PidFile::read(&pid_path).unwrap();
        assert_eq!(pid, Some(std::process::id()));
        drop(guard);
        assert!(PidFile::read(&pid_path).unwrap().is_none());
    }

    #[test]
    fn test_kill_no_pid_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        let pid_path = layout.pid_file();
        PidFile::remove(&pid_path);
        // Should succeed gracefully when no server is running
        assert!(crate::commands::pid::stop(&pid_path).is_ok());
    }
}
