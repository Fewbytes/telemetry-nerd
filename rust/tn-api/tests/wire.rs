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
    /// the investigation a fresh data dir starts with
    wid: String,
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
    // an unnamed MCP session's binding (it receives no deliveries): the first workspace's
    // messages are the pool's, so any consumer the tests name gets them
    let wid = tn_app::workspaces::binding(&app, "mcp-wire-test").unwrap();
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
        wid,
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

    /// `path` under the first workspace's `/api/w/{wid}`.
    fn w(&self, path: &str) -> String {
        format!("/api/w/{}{path}", self.wid)
    }

    /// `consumer`'s presence, `delivered_up_to` in the first workspace.
    async fn status(&self, consumer: &str) -> Value {
        self.get(&format!(
            "/api/channel/status?consumer={consumer}&workspace={}",
            self.wid
        ))
        .await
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

    /// Append `n` system events to the first workspace.
    async fn append(&self, n: usize) {
        self.append_in(&self.wid.clone(), n).await
    }

    async fn append_in(&self, wid: &str, n: usize) {
        let wid = wid.to_string();
        self.app
            .blocking(move |a| {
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
        self.post(&self.w("/threads"), json!({"text": text})).await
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
        let (status, _) = d.call("GET", &d.w("/panels"), host, None, b"").await;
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
        let (status, v) = d.call("GET", &d.w("/panels"), host, None, b"").await;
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
            .call("POST", &d.w("/query"), "localhost", ctype, br#"{"expr": "up"}"#)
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
            .call("POST", &d.w("/render-report"), "localhost", Some(ctype), report)
            .await;
        assert_eq!((status, &v), (200, &json!({"budget_exceeded": false})), "{ctype}");
    }
    let (status, v) = d
        .call(
            "POST",
            &d.w("/threads"),
            "localhost",
            Some("application/json; charset=utf-8"),
            br#"{"text": "why?"}"#,
        )
        .await;
    assert_eq!(status, 200, "{v}");
    let (status, _) = d
        .call(
            "POST",
            &d.w("/threads"),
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
        async move { d.post(&d.w("/render-report"), b).await["budget_exceeded"].clone() }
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
    d.post(&d.w("/render-report"), body.clone()).await;
    // a non-string panel id is not a 500
    let odd = json!({"panel": {"x": 1}, "render_ms": 250, "points": 1, "width_px": 400});
    d.post(&d.w("/render-report"), odd.clone()).await;
    let events = d.get(&d.w("/events?since=0")).await["events"].clone();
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

/// `subscribe(wid, since)`.
async fn subscribe(ws: &mut Ws, wid: &str, since: i64) {
    send(ws, json!({"type": "subscribe", "workspace_id": wid, "since": since})).await;
}

/// A fresh tab: its first frame is presence (subscribed to nothing).
async fn tab(d: &Daemon) -> Ws {
    let mut ws = d.ws("/ws", None).await;
    let p = recv(&mut ws).await;
    assert_eq!(
        (&p["kind"], &p["workspace_id"]),
        (&json!("presence"), &Value::Null),
        "{p}"
    );
    ws
}

#[tokio::test(flavor = "multi_thread")]
async fn ws_refuses_a_malformed_subscribe() {
    let d = daemon("since").await;
    for frame in [
        json!({"type": "subscribe"}),
        json!({"type": "subscribe", "workspace_id": d.wid, "since": -1}),
        json!({"type": "subscribe", "workspace_id": d.wid, "since": "1"}),
        json!({"type": "subscribe", "workspace_id": d.wid, "since": 1.5}),
        json!({"type": "nope"}),
    ] {
        let mut ws = tab(&d).await;
        send(&mut ws, frame.clone()).await;
        assert_eq!(close_code(&mut ws).await, 1003, "{frame}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ws_subscribe_replays_since_then_presence_then_streams_live() {
    let d = daemon("replay").await;
    d.append(2).await;
    let mut ws = tab(&d).await;
    subscribe(&mut ws, &d.wid, 1).await;
    assert_eq!(
        recv(&mut ws).await,
        json!({"type": "subscribed", "workspace_id": d.wid, "head": 2})
    );
    let e = recv(&mut ws).await;
    assert_eq!((&e["seq"], &e["workspace_id"]), (&json!(2), &json!(d.wid)));
    // after the replay, before live events: presence in the subscribed workspace
    let p = recv(&mut ws).await;
    assert_eq!((&p["kind"], &p["workspace_id"]), (&json!("presence"), &json!(d.wid)));
    d.append(1).await;
    assert_eq!(recv(&mut ws).await["seq"], 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn ws_replay_beyond_one_batch_has_no_gap() {
    let d = daemon("replay-batches").await;
    // replay reads 1000 events a batch: 2500 cross two batch edges
    d.append(2500).await;
    let mut ws = tab(&d).await;
    subscribe(&mut ws, &d.wid, 0).await;
    assert_eq!(recv(&mut ws).await["type"], "subscribed");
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
async fn ws_resubscribe_switches_streams_and_a_head_behind_since_is_reset() {
    let d = daemon("switch").await;
    let w2 = d.post("/api/workspaces", json!({"title": "two"})).await["workspace"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base1 = d.app.ws(&d.wid, |con| d.app.log.last_seq(con)).unwrap();
    let mut ws = tab(&d).await;
    // the registry frame of w2's creation came before the tab connected: none
    subscribe(&mut ws, &d.wid, base1).await;
    assert_eq!(recv(&mut ws).await["type"], "subscribed");
    assert_eq!(recv(&mut ws).await["kind"], "presence");
    subscribe(&mut ws, &w2, 0).await;
    assert_eq!(recv(&mut ws).await["workspace_id"], json!(w2), "subscribed to w2");
    // w2's replay (its workspace.created), then presence; w1's events no longer come
    loop {
        let f = recv(&mut ws).await;
        if f["kind"] == "presence" {
            assert_eq!(f["workspace_id"], json!(w2));
            break;
        }
        assert_eq!(f["workspace_id"], json!(w2), "{f}");
    }
    d.append(1).await;
    d.append_in(&w2, 1).await;
    let f = recv(&mut ws).await;
    assert_eq!(f["workspace_id"], json!(w2), "only w2's stream: {f}");
    // a since past the head (the tab holds another log's state): reset, not a replay
    subscribe(&mut ws, &d.wid, 10_000).await;
    let r = recv(&mut ws).await;
    assert_eq!(
        (&r["type"], &r["workspace_id"], &r["head"]),
        (&json!("reset"), &json!(d.wid), &json!(base1 + 1))
    );
    assert_eq!(recv(&mut ws).await["kind"], "presence");
    // an unknown workspace is gone
    subscribe(&mut ws, "w_zzzzzzzzzzzzzzzz", 0).await;
    assert_eq!(
        recv(&mut ws).await,
        json!({"type": "gone", "workspace_id": "w_zzzzzzzzzzzzzzzz"})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ws_global_frames_registry_notices_and_gone() {
    let d = daemon("global").await;
    let mut ws = tab(&d).await;
    subscribe(&mut ws, &d.wid, 0).await;
    while recv(&mut ws).await["kind"] != "presence" {}
    // an agent creates a workspace elsewhere: a registry frame and a notice; the tab stays
    let a = d.app.clone();
    let made = tokio::task::spawn_blocking(move || {
        tn_mcp::call_sync(
            &a,
            "workspace_create",
            serde_json::from_value(json!({"title": "elsewhere"})).unwrap(),
        )
    })
    .await
    .unwrap();
    let made: Value = serde_json::from_str(&scenario::text(&made)).unwrap();
    let w2 = made["workspace"]["id"].as_str().unwrap().to_string();
    let reg = recv(&mut ws).await;
    assert_eq!(
        (&reg["stream"], &reg["type"], &reg["workspace_id"]),
        (&json!("global"), &json!("workspace.created"), &json!(w2)),
        "{reg}"
    );
    let notice = recv(&mut ws).await;
    assert_eq!(
        (
            &notice["type"],
            &notice["workspace_id"],
            &notice["actor"],
            &notice["title"]
        ),
        (
            &json!("agent.notice"),
            &json!(w2),
            &json!("claude"),
            &json!("elsewhere")
        ),
        "{notice}"
    );
    // the user's own actions elsewhere are no notice; in the subscribed workspace an agent's
    // panel is an event of the stream, not a notice
    d.append_in(&w2, 1).await;
    quiet(&mut ws).await;
    // close, then delete, the subscribed workspace: registry frames, then gone
    d.post(&format!("/api/workspaces/{}/close", d.wid), json!({})).await;
    let mut seen = vec![];
    loop {
        let f = recv(&mut ws).await;
        if f["stream"] == "global" && f["type"] == "workspace.closed" {
            break;
        }
        seen.push(f);
    }
    assert!(seen.iter().all(|f| f["workspace_id"] == json!(d.wid)), "{seen:?}");
    d.post(&format!("/api/workspaces/{}/delete", d.wid), json!({"confirm": d.wid}))
        .await;
    loop {
        let f = recv(&mut ws).await;
        if f["type"] == "gone" {
            assert_eq!(f["workspace_id"], json!(d.wid));
            break;
        }
        // the stream's last events and the global log's delete (a global frame)
        assert!(f["stream"] == "global" || f["workspace_id"] == json!(d.wid), "{f}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ui_socket_gets_presence_frames() {
    let d = daemon("ui-presence").await;
    let mut ui = d.ws("/ws", None).await;
    assert_eq!(
        recv(&mut ui).await,
        json!({"kind": "presence", "status": "offline", "mode": null, "since_ms": null,
               "workspace_id": null, "delivered_up_to": 0, "undelivered": [], "bound": [], "sessions": []})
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
    // an ack names its delivery's workspace (seqs are per workspace)
    let mut br = d.ws("/ws/bridge", None).await;
    send(&mut br, json!({"type": "hello", "mode": "channel"})).await;
    send(&mut br, json!({"type": "ack", "up_to": 1})).await;
    assert_eq!(close_code(&mut br).await, 1003);
    d.until_status("claude", "status", json!("offline")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bridge_presence_delivery_and_ack() {
    let d = daemon("bridge").await;
    assert_eq!(
        d.status("claude").await,
        json!({"channel_active": false, "status": "offline", "mode": null, "workspace_id": d.wid,
               "delivered_up_to": 0, "undelivered": [], "bound": []})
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
        &d.w(&format!("/threads/{}/messages", asked["id"].as_str().unwrap())),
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
    assert_eq!(frame["workspace_id"], json!(d.wid), "{frame}");
    // an ack naming another workspace, or another seq, is not this delivery's: no cursor moves
    send(
        &mut br,
        json!({"type": "ack", "workspace_id": "w_zzzzzzzzzzzzzzzz", "up_to": up_to}),
    )
    .await;
    send(&mut br, json!({"type": "ack", "workspace_id": d.wid, "up_to": 99})).await;
    quiet(&mut br).await;
    assert_eq!(d.status("claude").await["delivered_up_to"], 0);
    send(
        &mut br,
        json!({"type": "ack", "workspace_id": frame["workspace_id"], "up_to": up_to}),
    )
    .await;
    let frame = recv(&mut br).await;
    let content = frame["content"].as_str().unwrap();
    assert!(
        content.contains("follow-up") && !content.contains("before the handshake"),
        "{frame}"
    );
    assert_eq!(d.status("claude").await["delivered_up_to"], up_to);
    send(
        &mut br,
        json!({"type": "ack", "workspace_id": frame["workspace_id"], "up_to": frame["up_to"]}),
    )
    .await;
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
    send(
        &mut second,
        json!({"type": "ack", "workspace_id": again["workspace_id"], "up_to": again["up_to"]}),
    )
    .await;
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
async fn an_unowned_message_reaches_one_session_and_a_bound_one_each_of_them() {
    // design section 9: nobody is bound to the first workspace, so its messages are the pool's
    let d = daemon("consumers").await;
    d.ask("why?").await;
    let mut pi = d.ws("/ws/bridge?consumer=pi-s1", None).await;
    send(&mut pi, json!({"type": "hello", "mode": "channel"})).await;
    send(&mut pi, json!({"type": "ready"})).await;
    let frame = recv(&mut pi).await;
    assert!(frame["content"].as_str().unwrap().contains("why?"), "{frame}");
    // a live pi channel does not refuse a Claude hook session, which does not get what is in
    // flight to pi
    assert_eq!(
        d.post("/api/channel/claim", json!({"consumer": "claude-s1"})).await,
        json!({"content": null})
    );
    assert_eq!(d.status("pi-s1").await["delivered_up_to"], 0);
    send(
        &mut pi,
        json!({"type": "ack", "workspace_id": frame["workspace_id"], "up_to": frame["up_to"]}),
    )
    .await;
    d.until_status("pi-s1", "delivered_up_to", frame["up_to"].clone()).await;
    assert_eq!(
        d.post("/api/channel/claim", json!({"consumer": "claude-s1"})).await,
        json!({"content": null}),
        "one session got it"
    );
    // bound to the workspace, a pi and a Claude session each get its messages (the Claude one
    // online by its hook-mode bridge, as tn-shell holds one)
    let mut hook = d.ws("/ws/bridge?consumer=claude-s1", None).await;
    send(&mut hook, json!({"type": "hello", "mode": "hook"})).await;
    d.until_status("claude-s1", "status", json!("terminal")).await;
    for a in ["pi-s1", "claude-s1"] {
        tn_app::workspaces::bind(&d.app, a, &d.wid).unwrap();
    }
    assert_eq!(d.status("pi-s1").await["bound"], json!(["claude-s1", "pi-s1"]));
    d.ask("and now?").await;
    let frame = recv(&mut pi).await;
    assert!(frame["content"].as_str().unwrap().contains("and now?"), "{frame}");
    let claim = d.post("/api/channel/claim", json!({"consumer": "claude-s1"})).await;
    assert!(claim["content"].as_str().unwrap().contains("and now?"), "{claim}");
    assert!(!claim["content"].as_str().unwrap().contains("why?"), "{claim}");
    // the claude kind is not live (its bridge takes no pushes), the pi kind is
    assert_eq!(d.status("claude-s1").await["status"], "terminal");
    assert_eq!(d.status("pi-s1").await["status"], "live");
    // the Claude session ends: the workspace's messages go to pi alone
    drop(hook);
    d.until_status("pi-s1", "bound", json!(["pi-s1"])).await;
}
