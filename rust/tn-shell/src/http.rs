//! The HTTP front: MCP at `/mcp` (served here), the UI's static files (served here), the
//! HTTP API (proxied to the daemon) and the websocket channels `/ws` and `/ws/bridge` (relayed).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ws::{self, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Request, State};
use axum::http::{HeaderMap, HeaderName, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use futures::{SinkExt, StreamExt};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};
use tower_http::services::ServeDir;

use crate::mcp::ShellHandler;

#[derive(Clone)]
pub struct Front {
    /// The fronted daemon, e.g. `http://127.0.0.1:41234`.
    pub upstream: String,
    pub client: reqwest::Client,
    /// Hostnames accepted in `Host` (DNS-rebinding guard, as the Python daemon's).
    pub allowed_hosts: Arc<Vec<String>>,
}

/// A client for the Python side. Idle pooled sockets are dropped well before uvicorn's 75 s
/// keep-alive so a request never lands on a socket the server is closing (3szb).
pub fn upstream_client() -> reqwest::Client {
    reqwest::Client::builder()
        .pool_idle_timeout(Duration::from_secs(20))
        .tcp_nodelay(true)
        .build()
        .expect("reqwest client")
}

pub fn router(front: Front, handler: ShellHandler, ui_dir: Option<PathBuf>) -> Router {
    let mut mcp_config = StreamableHttpServerConfig::default();
    // The UI's e2e helper and Claude Code speak 2025-06-18 with Mcp-Session-Id: keep sessions.
    mcp_config.legacy_session_mode = true;
    // No SSE priming event before the result: the e2e helper (and the Python server) put the
    // JSON-RPC response in the first `data:` line.
    mcp_config.sse_retry = None;
    mcp_config.allowed_hosts = front.allowed_hosts.iter().cloned().collect();
    // Origin allowlist as the Python daemon's mcp_transport_security: http and https, any port.
    mcp_config.allowed_origins = front
        .allowed_hosts
        .iter()
        .map(|h| h.trim_matches(['[', ']']))
        .map(|h| {
            if h.contains(':') {
                format!("[{h}]")
            } else {
                h.to_string()
            }
        })
        .flat_map(|h| [format!("http://{h}:*"), format!("https://{h}:*")])
        .collect();
    let mut sessions = LocalSessionManager::default();
    sessions.session_config.sse_retry = None; // same for in-session responses
    // rmcp keeps every completed response 60 s for a late SSE resume (Last-Event-ID): the bench's
    // 300 tools/list of 125 KB each held the front at 48 MB, 13 MB without (69ix.13). A response
    // still streaming stays resumable; a finished one is not resumed on loopback.
    sessions.session_config.completed_cache_ttl = Duration::ZERO;
    let mcp = StreamableHttpService::new(move || Ok(handler.clone()), Arc::new(sessions), mcp_config);

    let proxy_router: Router = Router::new().fallback(any(proxy)).with_state(front.clone());
    let app = Router::new()
        .nest_service("/mcp", mcp)
        .route("/ws", any(ws_relay))
        .route("/ws/bridge", any(ws_relay))
        .route("/api/{*rest}", any(proxy))
        .with_state(front.clone());
    let app = match ui_dir.filter(|d| d.join("index.html").exists()) {
        Some(dir) => app.fallback_service(ServeDir::new(dir).fallback(proxy_router)),
        None => app.fallback_service(proxy_router),
    };
    app.layer(middleware::from_fn_with_state(front, host_guard))
}

fn host_name(authority: &str) -> String {
    let a = authority.trim().to_ascii_lowercase();
    if let Some(rest) = a.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("").to_string();
    }
    a.rsplit_once(':').map(|(h, _)| h.to_string()).unwrap_or(a)
}

async fn host_guard(State(front): State<Front>, req: Request, next: Next) -> Response {
    let ok = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(|h| {
            let name = host_name(h);
            front
                .allowed_hosts
                .iter()
                .any(|a| a.trim_matches(['[', ']']).eq_ignore_ascii_case(&name))
        })
        .unwrap_or(false);
    if ok {
        next.run(req).await
    } else {
        (StatusCode::BAD_REQUEST, "Invalid host header").into_response()
    }
}

const HOP_BY_HOP: [&str; 8] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

fn forwardable(name: &HeaderName) -> bool {
    !HOP_BY_HOP.contains(&name.as_str())
}

/// Forward one HTTP request to Python, streaming both bodies.
async fn proxy(State(front): State<Front>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let path = parts.uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    let url = format!("{}{}", front.upstream, path);
    let mut headers = reqwest::header::HeaderMap::new();
    for (k, v) in parts.headers.iter().filter(|(k, _)| forwardable(k)) {
        headers.append(k.clone(), v.clone());
    }
    let upstream = front
        .client
        .request(parts.method, url)
        .headers(headers)
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await;
    match upstream {
        Ok(r) => {
            let mut out = Response::builder().status(r.status());
            if let Some(h) = out.headers_mut() {
                for (k, v) in r.headers().iter().filter(|(k, _)| forwardable(k)) {
                    h.append(k.clone(), v.clone());
                }
            }
            out.body(Body::from_stream(r.bytes_stream()))
                .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            axum::Json(serde_json::json!({
                "error": format!("compute server unreachable: {e}"),
                "hint": "the shell's daemon child is down; see its log",
            })),
        )
            .into_response(),
    }
}

/// Relay a websocket to the same path on Python. Python's own Origin check decides: the upstream
/// handshake carries the browser's Origin and Host, and a refusal there is a refusal here.
async fn ws_relay(State(front): State<Front>, req: Request) -> Response {
    let (mut parts, _body) = req.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/")
        .to_string();
    let ws_base = front.upstream.replacen("http", "ws", 1);
    let mut up_req = match format!("{ws_base}{path}").into_client_request() {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    };
    copy_header(&parts.headers, up_req.headers_mut(), header::ORIGIN);
    copy_header(&parts.headers, up_req.headers_mut(), header::HOST);
    let upstream = match tokio_tungstenite::connect_async(up_req).await {
        Ok((s, _)) => s,
        Err(tungstenite::Error::Http(resp)) => {
            return StatusCode::from_u16(resp.status().as_u16())
                .unwrap_or(StatusCode::BAD_GATEWAY)
                .into_response();
        }
        Err(e) => return (StatusCode::BAD_GATEWAY, format!("compute server unreachable: {e}")).into_response(),
    };
    let upgrade = match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        Ok(u) => u,
        Err(e) => return e.into_response(),
    };
    upgrade.on_upgrade(move |client| pump(client, upstream))
}

fn copy_header(from: &HeaderMap, to: &mut HeaderMap, name: HeaderName) {
    if let Some(v) = from.get(&name) {
        to.insert(name, v.clone());
    }
}

type UpstreamWs = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn pump(client: WebSocket, upstream: UpstreamWs) {
    let (mut c_tx, mut c_rx) = client.split();
    let (mut u_tx, mut u_rx) = upstream.split();
    let down = async {
        while let Some(Ok(m)) = u_rx.next().await {
            let out = match m {
                tungstenite::Message::Text(t) => ws::Message::Text(t.as_str().into()),
                tungstenite::Message::Binary(b) => ws::Message::Binary(b),
                tungstenite::Message::Close(f) => {
                    let _ = c_tx
                        .send(ws::Message::Close(f.map(|f| ws::CloseFrame {
                            code: f.code.into(),
                            reason: f.reason.as_str().into(),
                        })))
                        .await;
                    break;
                }
                _ => continue, // ping/pong: each hop answers its own
            };
            if c_tx.send(out).await.is_err() {
                break;
            }
        }
    };
    let up = async {
        while let Some(Ok(m)) = c_rx.next().await {
            let out = match m {
                ws::Message::Text(t) => tungstenite::Message::Text(t.as_str().into()),
                ws::Message::Binary(b) => tungstenite::Message::Binary(b),
                ws::Message::Close(f) => {
                    let _ = u_tx
                        .send(tungstenite::Message::Close(f.map(|f| {
                            tungstenite::protocol::CloseFrame {
                                code: f.code.into(),
                                reason: f.reason.as_str().into(),
                            }
                        })))
                        .await;
                    break;
                }
                _ => continue,
            };
            if u_tx.send(out).await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        _ = down => {},
        _ = up => {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_names() {
        assert_eq!(host_name("127.0.0.1:7070"), "127.0.0.1");
        assert_eq!(host_name("LocalHost"), "localhost");
        assert_eq!(host_name("[::1]:7070"), "::1");
        assert_eq!(host_name("[::1]"), "::1");
    }

    #[test]
    fn hop_by_hop_headers_stay_behind() {
        assert!(!forwardable(&header::CONNECTION));
        assert!(!forwardable(&header::TRANSFER_ENCODING));
        assert!(forwardable(&header::CONTENT_TYPE));
        assert!(forwardable(&header::HOST));
    }
}
