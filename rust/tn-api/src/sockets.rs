//! `/ws` (the UI's event stream: replay since `?since`, then live events of the workspace the
//! UI shows, presence and workspace frames) and `/ws/bridge` (a bridge's presence socket and
//! push deliveries to `channel`-mode bridges).
//!
//! Phase 2 of the scoping design: seqs are per workspace, so the stream carries one workspace's
//! events, `?workspace=` (else the one the UI shows when it connects) replayed, then live events
//! of whichever workspace the UI shows (`App::ui_view`; a `workspace` frame announces a change,
//! after which the UI reloads its snapshot and restarts its seq count). Each event names its
//! `workspace_id`. Global-log events (sources, deletes) are not streamed: phase 3 (ukbj.4)
//! replaces this stream with per-workspace subscriptions.

use std::collections::HashMap;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use serde_json::Value;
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

async fn close_policy(mut ws: WebSocket) {
    let _ = ws
        .send(Message::Close(Some(axum::extract::ws::CloseFrame {
            code: 1008,
            reason: "".into(),
        })))
        .await;
}

pub async fn events(
    State(api): State<Api>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let allowed = origin_ok(&api, &headers);
    let since: Option<i64> = q.get("since").map(|raw| raw.trim().parse::<i64>().unwrap_or(-1));
    let wid = q.get("workspace").filter(|w| !w.is_empty()).cloned();
    upgrade.on_upgrade(move |ws| async move {
        if !allowed || since.is_some_and(|s| s < 0) {
            return close_policy(ws).await;
        }
        events_session(api, ws, since, wid).await
    })
}

async fn events_session(api: Api, mut ws: WebSocket, since: Option<i64>, wid: Option<String>) {
    let app = api.app.clone();
    // subscribed first, so nothing is lost between replay and live; dedupe by seq
    let mut live = app.log.subscribe();
    let mut changes = app.presence.subscribe();
    let mut frames = app.subscribe_ui();
    let wid = wid.unwrap_or_else(|| app.ui_view());
    let start = match since {
        Some(s) => s,
        None => {
            let w = wid.clone();
            match app.blocking(move |a| a.ws(&w, |con| a.log.last_seq(con))).await {
                Ok(s) => s,
                Err(_) => return,
            }
        }
    };
    let mut last_sent = start;
    loop {
        let (from, w) = (last_sent, wid.clone());
        let batch = match app
            .blocking(move |a| a.ws(&w, |con| a.log.since(con, &w, from, 1000)))
            .await
        {
            Ok(b) => b,
            Err(_) => return,
        };
        if batch.is_empty() {
            break;
        }
        for e in batch {
            if !send(&mut ws, &e.to_json()).await {
                return;
            }
            last_sent = e.seq;
        }
    }
    let replayed = last_sent;
    let Ok(frame) = app.blocking(ui_presence_frame).await else {
        return;
    };
    if !send(&mut ws, &frame).await {
        return;
    }
    loop {
        tokio::select! {
            msg = ws.recv() => match msg {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
            f = frames.rx.recv() => match f {
                Ok(f) => if !send(&mut ws, &f).await { break },
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            },
            e = live.recv() => match e {
                Ok(e) => {
                    let seq = e.get("seq").and_then(Value::as_i64).unwrap_or(0);
                    let of = e.get("workspace_id").and_then(Value::as_str);
                    let here = of == Some(app.ui_view().as_str());
                    let seen = of == Some(wid.as_str()) && seq <= replayed;
                    if here && !seen && !send(&mut ws, &e).await {
                        break;
                    }
                }
                Err(RecvError::Lagged(n)) => tracing::warn!("ui socket lagged; dropped {n} events"),
                Err(RecvError::Closed) => break,
            },
            c = changes.recv() => match c {
                Ok(consumer) => {
                    // any consumer's change can alter the session list the UI shows
                    if consumer == UI_CONSUMER || tn_app::presence::kind_of(&consumer) != "ui" {
                        let Ok(frame) = app.blocking(ui_presence_frame).await else { break };
                        if !send(&mut ws, &frame).await {
                            break;
                        }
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
            // seqs are per workspace: the frame names it, else the delivery in flight does
            let wid = frame.get("workspace_id").and_then(Value::as_str);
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
