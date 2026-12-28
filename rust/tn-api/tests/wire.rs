//! Security and wire behaviour of the API (card ecef; the Python test_api.py,
//! test_api_workspace.py, test_presence.py and test_channel_dispatch.py dropped in 69ix.27.4):
//! the Host guard, the JSON content type, the websocket Origin check, `/ws` replay, the
//! `/ws/bridge` protocol (presence states, push delivery and acks for `channel`-mode bridges,
//! the hook's claim) and the render-report budget. HTTP goes through the router with tower;
//! websockets through a real listener on 127.0.0.1.

#[path = "../../tn-mcp/tests/scenario/mod.rs"]
mod scenario;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, header};
use futures::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tn_app::App;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tower::ServiceExt;

/// The daemon's default allowed hosts (tn-shell `settings::DEFAULT_ALLOWED_HOSTS`).
const HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];
const WAIT: Duration = Duration::from_secs(10);

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Daemon {
    app: Arc<App>,
    router: Router,
    addr: SocketAddr,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn daemon(name: &str) -> Daemon {
    let app = scenario::open(scenario::tmp(&format!("wire-{name}")));
    let api = tn_api::Api {
        app: app.clone(),
        allowed_hosts: Arc::new(HOSTS.iter().map(|h| h.to_string()).collect()),
    };
    let router = tn_api::router(api, tn_api::Ui::None);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = router.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, served).await;
    });
    Daemon {
        app,
        router,
        addr,
        server,
    }
}

impl Daemon {
    /// One HTTP request through the router: (status, JSON or text body).
    async fn call(&self, method: &str, path: &str, host: &str, ctype: Option<&str>, body: &[u8]) -> (u16, Value) {
        let mut req = Request::builder().method(method).uri(path).header(header::HOST, host);
        if let Some(c) = ctype {
            req = req.header(header::CONTENT_TYPE, c);
        }
        let resp = self
            .router
            .clone()
            .oneshot(req.body(Body::from(body.to_vec())).unwrap())
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let v = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::from(String::from_utf8_lossy(&bytes).into_owned()));
        (status, v)
    }

    async fn get(&self, path: &str) -> Value {
        let (status, v) = self.call("GET", path, "localhost", None, b"").await;
        assert_eq!(status, 200, "GET {path}: {v}");
        v
    }

    async fn post(&self, path: &str, body: Value) -> Value {
        let raw = serde_json::to_vec(&body).unwrap();
        let (status, v) = self
            .call("POST", path, "localhost", Some("application/json"), &raw)
            .await;
        assert_eq!(status, 200, "POST {path}: {v}");
        v
    }

    async fn status(&self, consumer: &str) -> Value {
        self.get(&format!("/api/channel/status?consumer={consumer}")).await
    }

    /// Poll the channel status until `field` of `consumer` is `want`.
    async fn until_status(&self, consumer: &str, field: &str, want: Value) {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let s = self.status(consumer).await;
            if s[field] == want {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{consumer} {field} never became {want}: {s}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn ws(&self, path: &str, origin: Option<&str>) -> Ws {
        let mut req = format!("ws://{}{path}", self.addr).into_client_request().unwrap();
        if let Some(o) = origin {
            req.headers_mut().insert("origin", o.parse().unwrap());
        }
        tokio_tungstenite::connect_async(req).await.unwrap().0
    }

    /// Append `n` system events to the workspace the UI shows.
    async fn append(&self, n: usize) {
        self.app
            .blocking(move |a| {
                let wid = a.ui_view();
                a.ws_tx(&wid, |tx| {
                    for _ in 0..n {
                        a.log.append(tx, "system", "x", None, json!({}))?;
                    }
                    Ok(())
                })
            })
            .await
            .unwrap();
    }

    async fn ask(&self, text: &str) -> Value {
        self.post("/api/threads", json!({"text": text})).await
    }
}

/// The next JSON frame (pings skipped); fails on a close or after [`WAIT`].
async fn recv(ws: &mut Ws) -> Value {
    loop {
        let msg = tokio::time::timeout(WAIT, ws.next())
            .await
            .expect("no frame in time")
            .expect("socket ended")
            .expect("socket error");
        match msg {
            Message::Text(t) => return serde_json::from_str(t.as_str()).unwrap(),
            Message::Ping(_) | Message::Pong(_) => {}
            other => panic!("expected a JSON frame, got {other:?}"),
        }
    }
}

/// Nothing arrives within a short while.
async fn quiet(ws: &mut Ws) {
    if let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_millis(300), ws.next()).await {
        panic!("expected no frame, got {m:?}");
    }
}

/// The close code the server sends next (data frames before it fail the test).
async fn close_code(ws: &mut Ws) -> u16 {
    loop {
        let msg = tokio::time::timeout(WAIT, ws.next()).await.expect("no close in time");
        match msg {
            Some(Ok(Message::Close(Some(f)))) => return u16::from(f.code),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            other => panic!("expected a close frame, got {other:?}"),
        }
    }
}

async fn send(ws: &mut Ws, v: Value) {
    ws.send(Message::Text(v.to_string().into())).await.unwrap();
}

// HTTP ------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn foreign_and_rebinding_host_headers_are_refused() {
    let d = daemon("hosts").await;
    for host in [
        "evil.example",
        "rebind.evil:7070",
        "localhost.evil.example",
        "127.0.0.1.evil:7070",
    ] {
        let (status, _) = d.call("GET", "/api/panels", host, None, b"").await;
        assert_eq!(status, 400, "{host}");
    }
    for host in [
        "localhost",
        "localhost:7070",
        "127.0.0.1",
        "127.0.0.1:7070",
        "[::1]",
        "[::1]:7070",
        "LOCALHOST:7070",
    ] {
        let (status, v) = d.call("GET", "/api/panels", host, None, b"").await;
        assert_eq!(status, 200, "{host}: {v}");
    }
    // the guard is in front of every route, the UI's included
    let (status, _) = d.call("GET", "/", "evil.example", None, b"").await;
    assert_eq!(status, 400);
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_refuses_a_foreign_host_and_origin() {
    let d = daemon("mcp").await;
    let init = serde_json::to_vec(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                   "clientInfo": {"name": "t", "version": "0"}},
    }))
    .unwrap();
    let mcp = |host: &'static str, origin: Option<&'static str>| {
        let mut req = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header(header::HOST, host)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream");
        if let Some(o) = origin {
            req = req.header(header::ORIGIN, o);
        }
        req.body(Body::from(init.clone())).unwrap()
    };
    let status = |req: Request<Body>| async { d.router.clone().oneshot(req).await.unwrap().status().as_u16() };
    let foreign = status(mcp("evil.example", None)).await;
    assert!(matches!(foreign, 400 | 421), "foreign Host answered {foreign}");
    let rebind = status(mcp("rebind.evil:7070", None)).await;
    assert!(matches!(rebind, 400 | 421), "rebinding Host answered {rebind}");
    let evil_origin = status(mcp("localhost:7070", Some("http://evil.example"))).await;
    assert!(
        (400..500).contains(&evil_origin),
        "foreign Origin answered {evil_origin}"
    );
    for origin in ["http://localhost:7070", "https://localhost:7070", "http://[::1]:7070"] {
        let ok = status(mcp("localhost:7070", Some(origin))).await;
        assert_eq!(ok, 200, "{origin}");
    }
    for host in ["localhost", "localhost:7070", "127.0.0.1:7070", "[::1]:7070"] {
        assert_eq!(status(mcp(host, None)).await, 200, "{host}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn posts_require_a_json_content_type() {
    let d = daemon("ctype").await;
    for ctype in [Some("text/plain"), None, Some("application/x-www-form-urlencoded")] {
        let (status, v) = d
            .call("POST", "/api/query", "localhost", ctype, br#"{"expr": "up"}"#)
            .await;
        assert_eq!(status, 415, "{ctype:?}: {v}");
        assert!(
            v["hint"].as_str().unwrap().contains("application/json"),
            "{ctype:?}: {v}"
        );
    }
    // a charset parameter (and any case) is still JSON
    let report = br#"{"panel": "p1", "render_ms": 1, "points": 1, "width_px": 400}"#;
    for ctype in ["application/json; charset=utf-8", "Application/JSON;charset=UTF-8"] {
        let (status, v) = d
            .call("POST", "/api/render-report", "localhost", Some(ctype), report)
            .await;
        assert_eq!((status, &v), (200, &json!({"budget_exceeded": false})), "{ctype}");
    }
    let (status, v) = d
        .call(
            "POST",
            "/api/threads",
            "localhost",
            Some("application/json; charset=utf-8"),
            br#"{"text": "why?"}"#,
        )
        .await;
    assert_eq!(status, 200, "{v}");
    let (status, _) = d
        .call(
            "POST",
            "/api/threads",
            "localhost",
            Some("text/plain"),
            br#"{"text": "why?"}"#,
        )
        .await;
    assert_eq!(status, 415);
}

#[tokio::test(flavor = "multi_thread")]
async fn render_report_budget_is_points_per_px_or_a_heatmap_area() {
    let d = daemon("render").await;
    let exceeded = |extra: Value| {
        let mut b = json!({"panel": "p1", "render_ms": 20, "points": 400, "width_px": 400});
        b.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let d = &d;
        async move { d.post("/api/render-report", b).await["budget_exceeded"].clone() }
    };
    assert_eq!(exceeded(json!({})).await, json!(false));
    assert_eq!(exceeded(json!({"render_ms": 250})).await, json!(true));
    assert_eq!(exceeded(json!({"render_ms": 5, "points": 5000})).await, json!(true));
    // a heatmap's budget is its area: width * height / PX_PER_CELL (8) cells
    assert_eq!(exceeded(json!({"points": 2000, "height_px": 260})).await, json!(false));
    assert_eq!(
        exceeded(json!({"points": 400 * 260 / 8, "height_px": 260})).await,
        json!(false)
    );
    assert_eq!(
        exceeded(json!({"points": 400 * 260 / 8 + 1, "height_px": 260})).await,
        json!(true)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn budget_event_nests_the_report() {
    let d = daemon("budget-event").await;
    let body = json!({"panel": "p1", "render_ms": 250, "points": 1, "width_px": 400, "type": "evil"});
    d.post("/api/render-report", body.clone()).await;
    // a non-string panel id is not a 500
    let odd = json!({"panel": {"x": 1}, "render_ms": 250, "points": 1, "width_px": 400});
    d.post("/api/render-report", odd.clone()).await;
    let events = d.get("/api/events?since=0").await["events"].clone();
    let got: Vec<_> = events
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "render.budget_exceeded")
        .map(|e| (e["object_id"].clone(), e["actor"].clone(), e["payload"].clone()))
        .collect();
    assert_eq!(
        got,
        vec![
            (json!("p1"), json!("user"), json!({"report": body})),
            (Value::Null, json!("user"), json!({"report": odd})),
        ]
    );
}

// /ws ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn ws_refuses_a_foreign_origin() {
    let d = daemon("origin").await;
    for path in ["/ws", "/ws/bridge"] {
        for origin in ["http://evil.example", "http://localhost.evil.example:7070", "null"] {
            let mut ws = d.ws(path, Some(origin)).await;
            assert_eq!(close_code(&mut ws).await, 1008, "{path} {origin}");
        }
    }
    for origin in [Some("http://[::1]:7070"), Some("http://localhost:7070"), None] {
        let mut ws = d.ws("/ws", origin).await;
        assert_eq!(recv(&mut ws).await["kind"], "presence", "{origin:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ws_refuses_a_bad_since() {
    let d = daemon("since").await;
    for since in ["abc", "-1", "1.5", ""] {
        let mut ws = d.ws(&format!("/ws?since={since}"), None).await;
        assert_eq!(close_code(&mut ws).await, 1008, "since={since:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ws_replays_since_then_presence_then_streams_live() {
    let d = daemon("replay").await;
    d.append(2).await;
    let mut ws = d.ws("/ws?since=1", None).await;
    assert_eq!(recv(&mut ws).await["seq"], 2);
    // after the replay, before live events
    assert_eq!(recv(&mut ws).await["kind"], "presence");
    d.append(1).await;
    assert_eq!(recv(&mut ws).await["seq"], 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn ws_replay_beyond_one_batch_has_no_gap() {
    let d = daemon("replay-batches").await;
    // replay reads 1000 events a batch: 2500 cross two batch edges
    d.append(2500).await;
    let mut ws = d.ws("/ws?since=0", None).await;
    let mut seqs = Vec::new();
    for _ in 0..2500 {
        seqs.push(recv(&mut ws).await["seq"].as_i64().unwrap());
    }
    assert_eq!(seqs, (1..=2500).collect::<Vec<i64>>());
    assert_eq!(recv(&mut ws).await["kind"], "presence");
    // and nothing replayed comes again live
    d.append(1).await;
    assert_eq!(recv(&mut ws).await["seq"], 2501);
}

#[tokio::test(flavor = "multi_thread")]
async fn ui_socket_gets_presence_frames() {
    let d = daemon("ui-presence").await;
    let mut ui = d.ws("/ws?since=0", None).await;
    assert_eq!(
        recv(&mut ui).await,
        json!({"kind": "presence", "status": "offline", "mode": null, "since_ms": null,
               "workspace_id": d.app.ui_view(), "delivered_up_to": 0, "sessions": []})
    );
    let mut br = d.ws("/ws/bridge", None).await;
    send(&mut br, json!({"type": "hello", "mode": "hook"})).await;
    let frame = recv(&mut ui).await;
    assert_eq!(
        (&frame["kind"], &frame["status"]),
        (&json!("presence"), &json!("terminal"))
    );
    // the bridge's hello changed the session list the UI carries (dtk)
    let sessions: Vec<_> = frame["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["consumer"].clone(),
                s["kind"].clone(),
                s["status"].clone(),
                s["mode"].clone(),
            )
        })
        .collect();
    assert_eq!(
        sessions,
        vec![(json!("claude"), json!("claude"), json!("terminal"), json!("hook"))]
    );
    drop(br);
    let frame = recv(&mut ui).await;
    assert_eq!(
        (&frame["kind"], &frame["status"]),
        (&json!("presence"), &json!("offline"))
    );
}

// /ws/bridge ----------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn bridge_frames_before_hello_or_malformed_are_refused() {
    let d = daemon("bridge-refused").await;
    for frame in [
        json!({"type": "ready"}),
        json!({"type": "ack", "up_to": 1}),
        json!({"type": "mode", "mode": "channel"}),
        json!({"type": "hello"}),
        json!({"type": "hello", "mode": "push"}),
        json!({"mode": "hook"}),
    ] {
        let mut br = d.ws("/ws/bridge", None).await;
        send(&mut br, frame.clone()).await;
        assert_eq!(close_code(&mut br).await, 1003, "{frame}");
    }
    let mut br = d.ws("/ws/bridge", None).await;
    br.send(Message::Text("{not json".into())).await.unwrap();
    assert_eq!(close_code(&mut br).await, 1003);
    let mut br = d.ws("/ws/bridge", None).await;
    send(&mut br, json!({"type": "hello", "mode": "channel"})).await;
    send(&mut br, json!({"type": "ack", "up_to": "1"})).await;
    assert_eq!(close_code(&mut br).await, 1003);
    d.until_status("claude", "status", json!("offline")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bridge_presence_delivery_and_ack() {
    let d = daemon("bridge").await;
    assert_eq!(
        d.status("claude").await,
        json!({"channel_active": false, "status": "offline", "mode": null, "delivered_up_to": 0})
    );
    let asked = d.ask("asked before the handshake").await;
    let mut br = d.ws("/ws/bridge?consumer=claude", None).await;
    send(&mut br, json!({"type": "hello", "mode": "channel"})).await;
    // connected but not ready (session unobserved): terminal, and nothing is pushed yet
    d.until_status("claude", "status", json!("terminal")).await;
    quiet(&mut br).await;
    send(&mut br, json!({"type": "ready"})).await;
    let frame = recv(&mut br).await;
    assert_eq!(frame["type"], "deliver");
    assert!(
        frame["content"]
            .as_str()
            .unwrap()
            .contains("asked before the handshake"),
        "{frame}"
    );
    assert_eq!(frame["meta"]["thread"], asked["id"]);
    let status = d.status("claude").await;
    assert_eq!(
        (&status["status"], &status["channel_active"]),
        (&json!("live"), &json!(true))
    );
    assert_eq!(status["delivered_up_to"], 0, "not acked yet");
    // one batch in flight: a new ask waits for the ack
    d.post(
        &format!("/api/threads/{}/messages", asked["id"].as_str().unwrap()),
        json!({"text": "follow-up"}),
    )
    .await;
    quiet(&mut br).await;
    // the hook is refused while a channel bridge is live
    assert_eq!(
        d.post("/api/channel/claim", json!({"consumer": "claude"})).await,
        json!({"content": null, "live": true})
    );
    let up_to = frame["up_to"].clone();
    send(&mut br, json!({"type": "ack", "up_to": up_to})).await;
    let frame = recv(&mut br).await;
    let content = frame["content"].as_str().unwrap();
    assert!(
        content.contains("follow-up") && !content.contains("before the handshake"),
        "{frame}"
    );
    assert_eq!(d.status("claude").await["delivered_up_to"], up_to);
    send(&mut br, json!({"type": "ack", "up_to": frame["up_to"]})).await;
    d.until_status("claude", "delivered_up_to", frame["up_to"].clone())
        .await;
    quiet(&mut br).await;
    drop(br);
    d.until_status("claude", "status", json!("offline")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn hook_bridge_upgrades_to_channel_after_the_handshake() {
    let d = daemon("bridge-mode").await;
    d.ask("why?").await;
    let mut br = d.ws("/ws/bridge", None).await;
    send(&mut br, json!({"type": "hello", "mode": "hook"})).await;
    send(&mut br, json!({"type": "ready"})).await;
    d.until_status("claude", "mode", json!("hook")).await;
    assert_eq!(d.status("claude").await["status"], "terminal");
    // a hook bridge never gets deliveries
    quiet(&mut br).await;
    send(&mut br, json!({"type": "mode", "mode": "channel"})).await;
    d.until_status("claude", "status", json!("live")).await;
    assert_eq!(d.status("claude").await["mode"], "channel");
    let frame = recv(&mut br).await;
    assert!(frame["content"].as_str().unwrap().contains("why?"), "{frame}");
}

#[tokio::test(flavor = "multi_thread")]
async fn earliest_live_bridge_delivers_and_an_unacked_batch_is_redelivered() {
    let d = daemon("bridge-deliverer").await;
    let mut hook = d.ws("/ws/bridge", None).await;
    send(&mut hook, json!({"type": "hello", "mode": "hook"})).await;
    let mut first = d.ws("/ws/bridge", None).await;
    send(&mut first, json!({"type": "hello", "mode": "channel"})).await;
    let mut second = d.ws("/ws/bridge", None).await;
    send(&mut second, json!({"type": "hello", "mode": "channel"})).await;
    // the second goes live first; the deliverer is still the earliest-connected live one
    send(&mut second, json!({"type": "ready"})).await;
    d.until_status("claude", "status", json!("live")).await;
    send(&mut first, json!({"type": "ready"})).await;
    let sessions = d.get("/api/channel/sessions").await;
    assert_eq!(sessions["sessions"][0]["mode"], "channel", "{sessions}");
    // let first's ready land before anything is pending
    tokio::time::sleep(Duration::from_millis(200)).await;
    d.ask("which one?").await;
    let sent = recv(&mut first).await;
    assert!(sent["content"].as_str().unwrap().contains("which one?"));
    quiet(&mut second).await;
    quiet(&mut hook).await;
    // first goes away without acking: the batch is pending again, for the next deliverer
    drop(first);
    let again = recv(&mut second).await;
    assert_eq!(again["up_to"], sent["up_to"]);
    assert_eq!(again["content"], sent["content"]);
    assert_eq!(d.status("claude").await["delivered_up_to"], 0);
    send(&mut second, json!({"type": "ack", "up_to": again["up_to"]})).await;
    d.until_status("claude", "delivered_up_to", again["up_to"].clone())
        .await;
    drop(second);
    // the hook bridge remains: terminal, not offline
    d.until_status("claude", "status", json!("terminal")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn hook_claim_while_live_then_after() {
    let d = daemon("claim").await;
    let asked = d.ask("why?").await;
    let mut br = d.ws("/ws/bridge", None).await;
    send(&mut br, json!({"type": "hello", "mode": "channel"})).await;
    send(&mut br, json!({"type": "ready"})).await;
    d.until_status("claude", "status", json!("live")).await;
    assert_eq!(
        d.post("/api/channel/claim", json!({"consumer": "claude"})).await,
        json!({"content": null, "live": true})
    );
    // another session of the same kind is refused too
    assert_eq!(
        d.post("/api/channel/claim", json!({"consumer": "claude-s2"})).await,
        json!({"content": null, "live": true})
    );
    drop(br);
    d.until_status("claude", "status", json!("offline")).await;
    let claim = d.post("/api/channel/claim", json!({"consumer": "claude"})).await;
    assert!(claim["content"].as_str().unwrap().contains("why?"), "{claim}");
    assert_eq!(claim["batches"][0]["meta"]["thread"], asked["id"]);
    let seqs = claim["seqs"].clone();
    assert_eq!(seqs.as_array().map(Vec::len), Some(1), "{claim}");
    // `<wid>:<seq>`: seqs are per workspace
    let (wid, seq) = seqs[0].as_str().unwrap().split_once(':').unwrap();
    assert_eq!(claim["batches"][0]["workspace_id"], json!(wid));
    assert_eq!(
        d.status("claude").await["delivered_up_to"],
        json!(seq.parse::<i64>().unwrap())
    );
    assert_eq!(
        d.post("/api/channel/claim", json!({"consumer": "claude"})).await,
        json!({"content": null})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn consumers_of_different_kinds_keep_their_own_cursors() {
    let d = daemon("consumers").await;
    d.ask("why?").await;
    let mut pi = d.ws("/ws/bridge?consumer=pi-s1", None).await;
    send(&mut pi, json!({"type": "hello", "mode": "channel"})).await;
    send(&mut pi, json!({"type": "ready"})).await;
    let frame = recv(&mut pi).await;
    assert!(frame["content"].as_str().unwrap().contains("why?"), "{frame}");
    // a live pi channel does not refuse a Claude hook session, nor take its events
    let claim = d.post("/api/channel/claim", json!({"consumer": "claude-s1"})).await;
    assert!(claim["content"].as_str().unwrap().contains("why?"), "{claim}");
    assert_eq!(d.status("pi-s1").await["delivered_up_to"], 0);
    send(&mut pi, json!({"type": "ack", "up_to": frame["up_to"]})).await;
    d.until_status("pi-s1", "delivered_up_to", frame["up_to"].clone()).await;
    assert_eq!(
        d.post("/api/channel/claim", json!({"consumer": "claude-s1"})).await,
        json!({"content": null})
    );
    // the claude kind is not live, the pi kind is
    assert_eq!(d.status("claude-s1").await["status"], "offline");
    assert_eq!(d.status("pi-s1").await["status"], "live");
}
