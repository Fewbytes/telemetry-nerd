//! `/ws` (a UI tab's socket) and `/ws/bridge` (a bridge's presence socket and push deliveries
//! to `channel`-mode bridges).
//!
//! `/ws` (design-docs/workspace-scoping.md section 8) carries the global stream and at most one
//! workspace stream:
//!
//! - tab to daemon: `{"type": "subscribe", "workspace_id": W, "since": n}` replaces any previous
//!   subscription (`{"type": "unsubscribe"}` drops it);
//! - daemon to tab: `{"type": "subscribed", "workspace_id": W, "head": h}`, then W's events with
//!   `seq > n` in order (each names `workspace_id`); `{"type": "reset", ...}` instead when
//!   `n > h` (the tab holds state of a log that is not this one); `{"type": "gone", ...}` when W
//!   is deleted or unknown;
//! - global frames, `{"stream": "global", ...}`: the global log's events (sources, workspace
//!   deletes), registry changes of any workspace (created, updated, closed, reopened), and
//!   agent notices (an agent drew, made a panel, wrote or created a workspace somewhere the tab
//!   is not subscribed to: the tab shows a notice, it never moves);
//! - presence frames (`kind: presence`), with `delivered_up_to` in the subscribed workspace.
//!
//! The workspace stream is read from the workspace's log, not from the live fan-out: a live
//! event only says "there is more", so events are sent in seq order with no gap even when
//! fan-outs arrive out of order or lag.

use std::collections::HashMap;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::{Api, UI_CONSUMER, ui_presence_frame};

fn origin_ok(api: &Api, headers: &HeaderMap) -> bool {
    match headers.get("origin").and_then(|o| o.to_str().ok()) {
        None => true,
        Some(o) => api.origin_allowed(o),
    }
}

async fn send(ws: &mut WebSocket, v: &Value) -> bool {
    ws.send(Message::Text(v.to_string().into())).await.is_ok()
}

async fn close_with(mut ws: WebSocket, code: u16) {
    let _ = ws
        .send(Message::Close(Some(axum::extract::ws::CloseFrame {
            code,
            reason: "".into(),
        })))
        .await;
}

async fn close_policy(ws: WebSocket) {
    close_with(ws, 1008).await
}

pub async fn events(State(api): State<Api>, headers: HeaderMap, upgrade: WebSocketUpgrade) -> Response {
    let allowed = origin_ok(&api, &headers);
    upgrade.on_upgrade(move |ws| async move {
        if !allowed {
            return close_policy(ws).await;
        }
        events_session(api, ws).await
    })
}

/// Registry changes every tab hears of (its workspace list), whichever workspace they are in.
const REGISTRY: [&str; 4] = [
    "workspace.created",
    "workspace.updated",
    "workspace.closed",
    "workspace.reopened",
];

/// What an agent does that a tab showing another workspace is told of (design section 6).
const NOTICED: [&str; 5] = [
    "panel.created",
    "panel_group.created",
    "thread.message",
    "finding.created",
    "workspace.created",
];

/// A tab -> daemon frame.
enum Up {
    Subscribe { wid: String, since: i64 },
    Unsubscribe,
}

fn parse_up(text: &str) -> Result<Up, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    match v.get("type").and_then(Value::as_str) {
        Some("subscribe") => {
            let wid = v
                .get("workspace_id")
                .and_then(Value::as_str)
                .filter(|w| !w.is_empty())
                .ok_or("subscribe without a workspace_id")?;
            let since = match v.get("since") {
                None | Some(Value::Null) => 0,
                Some(n) => n
                    .as_i64()
                    .filter(|n| *n >= 0)
                    .ok_or("since must be a seq (an integer >= 0)")?,
            };
            Ok(Up::Subscribe {
                wid: wid.to_string(),
                since,
            })
        }
        Some("unsubscribe") => Ok(Up::Unsubscribe),
        other => Err(format!("unknown frame type {other:?}")),
    }
}

/// The subscribed workspace and the last seq sent of it.
struct Sub {
    wid: String,
    sent: i64,
}

/// Whether a tab may view `wid` (open or closed; not being deleted, not unknown).
async fn alive(app: &std::sync::Arc<tn_app::App>, wid: &str) -> bool {
    let w = wid.to_string();
    matches!(
        app.blocking(move |a| a.state(&w)).await.as_deref(),
        Ok("open" | "closed")
    )
}

/// Send `sub`'s events after `sub.sent`, in order, from its log. False: the socket is gone.
/// A workspace that went away meanwhile sends `gone` and ends the subscription.
async fn pump(app: &std::sync::Arc<tn_app::App>, ws: &mut WebSocket, sub: &mut Option<Sub>) -> bool {
    loop {
        let Some(s) = sub.as_mut() else { return true };
        let (from, w) = (s.sent, s.wid.clone());
        let batch = app
            .blocking(move |a| a.ws(&w, |con| a.log.since(con, &w, from, 1000)))
            .await;
        let batch = match batch {
            Ok(b) => b,
            Err(_) => {
                let gone = json!({"type": "gone", "workspace_id": s.wid});
                *sub = None;
                return send(ws, &gone).await;
            }
        };
        if batch.is_empty() {
            return true;
        }
        for e in batch {
            if !send(ws, &e.to_json()).await {
                return false;
            }
            s.sent = e.seq;
        }
    }
}

/// `subscribe(W, since)`: `subscribed` (or `reset`, or `gone`), then W's events after `since`.
async fn subscribe(
    app: &std::sync::Arc<tn_app::App>,
    ws: &mut WebSocket,
    sub: &mut Option<Sub>,
    wid: String,
    since: i64,
) -> bool {
    if !alive(app, &wid).await {
        *sub = None;
        return send(ws, &json!({"type": "gone", "workspace_id": wid})).await;
    }
    let w = wid.clone();
    let Ok(head) = app.blocking(move |a| a.ws(&w, |con| a.log.last_seq(con))).await else {
        *sub = None;
        return send(ws, &json!({"type": "gone", "workspace_id": wid})).await;
    };
    let (frame, sent) = if since > head {
        (json!({"type": "reset", "workspace_id": wid, "head": head}), head)
    } else {
        (json!({"type": "subscribed", "workspace_id": wid, "head": head}), since)
    };
    if !send(ws, &frame).await {
        return false;
    }
    *sub = Some(Sub { wid, sent });
    pump(app, ws, sub).await && presence(app, ws, sub).await
}

async fn presence(app: &std::sync::Arc<tn_app::App>, ws: &mut WebSocket, sub: &Option<Sub>) -> bool {
    let w = sub.as_ref().map(|s| s.wid.clone());
    match app.blocking(move |a| ui_presence_frame(a, w.as_deref())).await {
        Ok(frame) => send(ws, &frame).await,
        // the subscribed workspace went away: the next pump says so
        Err(_) => true,
    }
}

/// The global frames a live event makes for a tab subscribed to `sub` (empty: none).
async fn global_frames(app: &std::sync::Arc<tn_app::App>, e: &Value, sub: Option<&str>) -> Vec<Value> {
    let kind = e.get("type").and_then(Value::as_str).unwrap_or_default();
    let Some(wid) = e.get("workspace_id").and_then(Value::as_str) else {
        // the global log (daemon.db): sources, workspace deletes
        let mut f = e.clone();
        f["stream"] = json!("global");
        return vec![f];
    };
    let mut out = Vec::new();
    if REGISTRY.contains(&kind) {
        out.push(json!({"stream": "global", "type": kind, "workspace_id": wid, "actor": e["actor"]}));
    }
    if e["actor"] == "claude" && NOTICED.contains(&kind) && sub != Some(wid) {
        let w = wid.to_string();
        let title = app
            .blocking(move |a| a.global(|con| tn_app::workspaces::row(con, &w)))
            .await
            .map(|r| r.title)
            .unwrap_or_default();
        let p = &e["payload"];
        let summary = ["question", "title", "text", "claim"]
            .iter()
            .find_map(|k| p.get(*k).and_then(Value::as_str))
            .map(|t| tn_app::workspaces::cut(t, 120));
        out.push(json!({
            "stream": "global", "type": "agent.notice", "workspace_id": wid, "actor": e["actor"],
            "event": kind, "object": e["object_id"], "title": title, "summary": summary,
        }));
    }
    out
}

async fn events_session(api: Api, mut ws: WebSocket) {
    let app = api.app.clone();
    // subscribed before anything is read, so nothing falls between a read and the live stream
    let mut live = app.log.subscribe();
    let mut changes = app.presence.subscribe();
    let mut sub: Option<Sub> = None;
    if !presence(&app, &mut ws, &sub).await {
        return;
    }
    loop {
        tokio::select! {
            msg = ws.recv() => match msg {
                Some(Ok(Message::Text(t))) => match parse_up(t.as_str()) {
                    Ok(Up::Subscribe { wid, since }) => {
                        if !subscribe(&app, &mut ws, &mut sub, wid, since).await {
                            break;
                        }
                    }
                    Ok(Up::Unsubscribe) => {
                        sub = None;
                        if !presence(&app, &mut ws, &sub).await {
                            break;
                        }
                    }
                    Err(e) => {
                        tracing::warn!("ui socket: bad frame {:?}: {e}", t.as_str());
                        return close_with(ws, 1003).await;
                    }
                },
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
            e = live.recv() => match e {
                Ok(e) => {
                    let of = e.get("workspace_id").and_then(Value::as_str);
                    let mine = sub.as_ref().is_some_and(|s| Some(s.wid.as_str()) == of);
                    for f in global_frames(&app, &e, sub.as_ref().map(|s| s.wid.as_str())).await {
                        if !send(&mut ws, &f).await {
                            return;
                        }
                    }
                    // the global log's delete of the subscribed workspace
                    let deleted = of.is_none()
                        && e["type"] == "workspace.deleted"
                        && sub.as_ref().is_some_and(|s| e["object_id"] == json!(s.wid));
                    if deleted {
                        let gone = json!({"type": "gone", "workspace_id": e["object_id"]});
                        sub = None;
                        if !send(&mut ws, &gone).await {
                            break;
                        }
                    } else if mine && !pump(&app, &mut ws, &mut sub).await {
                        break;
                    }
                }
                Err(RecvError::Lagged(n)) => {
                    // the log is durable: catch the subscribed workspace up from it
                    tracing::warn!("ui socket lagged; {n} live events dropped, reading the log");
                    if !pump(&app, &mut ws, &mut sub).await {
                        break;
                    }
                }
                Err(RecvError::Closed) => break,
            },
            c = changes.recv() => match c {
                Ok(consumer) => {
                    // any consumer's change can alter the session list the UI shows
                    if (consumer == UI_CONSUMER || tn_app::presence::kind_of(&consumer) != "ui")
                        && !presence(&app, &mut ws, &sub).await
                    {
                        break;
                    }
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            },
        }
    }
}

pub async fn bridge(
    State(api): State<Api>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let allowed = origin_ok(&api, &headers);
    let consumer = q.get("consumer").cloned().unwrap_or_else(|| UI_CONSUMER.to_string());
    upgrade.on_upgrade(move |ws| async move {
        if !allowed {
            return close_policy(ws).await;
        }
        bridge_session(api, ws, consumer).await
    })
}

/// Apply one bridge -> daemon frame; returns the connection id.
fn bridge_frame(app: &tn_app::App, consumer: &str, conn: Option<u64>, frame: &Value) -> Result<u64, String> {
    let kind = frame
        .get("type")
        .and_then(Value::as_str)
        .ok_or("frame without a type")?;
    let mode = || -> Result<String, String> {
        let m = frame
            .get("mode")
            .and_then(Value::as_str)
            .ok_or("frame without a mode")?;
        if !tn_app::presence::MODES.contains(&m) {
            return Err(format!("unknown mode {m:?}"));
        }
        Ok(m.to_string())
    };
    if kind == "hello" {
        let m = mode()?;
        return Ok(match conn {
            None => app.presence.connect(consumer, &m),
            Some(c) => {
                app.presence.update(c, Some(&m), None);
                c
            }
        });
    }
    let conn = conn.ok_or_else(|| format!("{kind:?} before hello"))?;
    match kind {
        "mode" => app.presence.update(conn, Some(&mode()?), None),
        "ready" => app.presence.update(conn, None, Some(true)),
        "ack" => {
            let up_to = frame
                .get("up_to")
                .and_then(|v| if v.is_i64() || v.is_u64() { v.as_i64() } else { None })
                .ok_or("ack up_to must be an integer")?;
            // seqs are per workspace: the ack names the delivery's (design section 9)
            let wid = frame
                .get("workspace_id")
                .and_then(Value::as_str)
                .ok_or("ack without a workspace_id")?;
            app.ack(consumer, conn, wid, up_to).map_err(|e| e.to_string())?;
        }
        other => return Err(format!("unknown frame type {other:?}")),
    }
    Ok(conn)
}

async fn bridge_session(api: Api, mut ws: WebSocket, consumer: String) {
    let app = api.app.clone();
    let mut live = app.log.subscribe();
    let mut changes = app.presence.subscribe();
    let mut conn: Option<u64> = None;
    loop {
        tokio::select! {
            msg = ws.recv() => match msg {
                Some(Ok(Message::Text(t))) => {
                    let parsed: Result<Value, String> = serde_json::from_str(t.as_str()).map_err(|e| e.to_string());
                    let c = consumer.clone();
                    let res = match parsed {
                        Ok(frame) => app.blocking(move |a| {
                            bridge_frame(a, &c, conn, &frame).map_err(tn_app::AppError::Invalid)
                        }).await,
                        Err(e) => Err(tn_app::AppError::Invalid(e)),
                    };
                    match res {
                        Ok(c) => conn = Some(c),
                        Err(e) => {
                            tracing::warn!("bridge: bad frame {:?}: {e}", t.as_str());
                            let _ = ws.send(Message::Close(Some(axum::extract::ws::CloseFrame { code: 1003, reason: "".into() }))).await;
                            break;
                        }
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
            e = live.recv() => if let Err(RecvError::Closed) = e { break },
            c = changes.recv() => if let Err(RecvError::Closed) = c { break },
        }
        // every wake-up is a chance to deliver (readiness, deliverer choice, one in flight)
        if let Some(c) = conn {
            let who = consumer.clone();
            match app.blocking(move |a| a.next_delivery(&who, c)).await {
                Ok(Some(frame)) => {
                    if !send(&mut ws, &frame).await {
                        break;
                    }
                }
                Ok(None) => {}
                Err(e) => tracing::warn!("bridge delivery failed: {e}"),
            }
        }
    }
    if let Some(c) = conn {
        app.dropped(c);
        app.presence.disconnect(c);
    }
}
