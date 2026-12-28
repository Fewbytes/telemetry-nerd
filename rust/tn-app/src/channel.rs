//! Delivery of pending UI events to sessions (port of `channel/dispatch.py`; design section 9).
//! Two paths share one cursor per (consumer, workspace), kept in the workspace's file: push
//! (`deliver` frames on `/ws/bridge` to a `channel`-mode bridge, the pi extension; acked by the
//! bridge) and hook (`claim` peeks and acks at once; Claude Code's UserPromptSubmit hook),
//! refused while a push bridge of the same kind is live.
//!
//! Deliveries stay global (the user talks to Claude from any workspace), but a batch holds one
//! workspace's events: the workspace whose oldest pending event is oldest goes first. Its `meta`
//! names it, and its text starts with `[<title> (<wid>)]` when it is not the session's binding.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::{Value, json};

use crate::app::App;
use crate::describe::format_channel;
use crate::error::Result;
use crate::events::Event;
use crate::presence::kind_of;

#[derive(Default)]
pub struct Dispatch {
    /// consumer -> (bridge connection, workspace, up_to) of its unacked delivery
    in_flight: Mutex<HashMap<String, (u64, String, i64)>>,
}

/// One workspace's pending batch.
struct Batch {
    wid: String,
    title: String,
    intentional: Vec<Event>,
    ambient: Vec<Event>,
    up_to: i64,
}

impl App {
    /// Every pending batch of `consumer` over every open or closed workspace, the workspace
    /// whose oldest pending event is oldest first.
    fn pending_all(&self, consumer: &str) -> Result<Vec<Batch>> {
        let mut out: Vec<Batch> = Vec::new();
        for r in self.global(crate::workspaces::all)? {
            let (intentional, ambient, up_to) = self.ws(&r.id, |con| {
                self.log.seed_consumer(con, consumer, kind_of(consumer))?;
                self.log.peek(con, &r.id, consumer)
            })?;
            if intentional.is_empty() {
                continue;
            }
            out.push(Batch {
                wid: r.id.into_string(),
                title: r.title,
                intentional,
                ambient,
                up_to,
            });
        }
        out.sort_by_key(|b| b.intentional[0].ts_ms);
        Ok(out)
    }

    /// The oldest pending batch of `consumer` (a push delivery: one in flight at a time).
    fn pending(&self, consumer: &str) -> Result<Option<Batch>> {
        Ok(self.pending_all(consumer)?.into_iter().next())
    }

    /// The delivery text and meta of `b` for `consumer` (an agent id: its binding decides
    /// whether the text names the workspace).
    fn format(&self, consumer: &str, b: &Batch) -> Result<(String, Value)> {
        let bound = crate::workspaces::bound_of(self, consumer)?;
        let elsewhere = (bound.as_deref() != Some(b.wid.as_str())).then_some(b.title.as_str());
        Ok(format_channel(&b.wid, elsewhere, &b.intentional, &b.ambient))
    }

    /// The `deliver` frame for bridge `conn`, or None when it should get nothing now.
    pub fn next_delivery(&self, consumer: &str, conn: u64) -> Result<Option<Value>> {
        if self.presence.deliverer(consumer) != Some(conn) {
            return Ok(None);
        }
        let mut flight = self.dispatch.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        if flight.contains_key(consumer) {
            return Ok(None);
        }
        let Some(b) = self.pending(consumer)? else {
            return Ok(None);
        };
        let (content, meta) = self.format(consumer, &b)?;
        flight.insert(consumer.to_string(), (conn, b.wid.clone(), b.up_to));
        Ok(Some(json!({
            "type": "deliver", "workspace_id": b.wid, "up_to": b.up_to, "content": content, "meta": meta,
        })))
    }

    /// Bridge `conn` acked its delivery: `{workspace_id, up_to}` (design section 9). Only the
    /// delivery in flight on `conn` is acked; any other ack (stale, of another workspace or
    /// another seq) moves no cursor, so a cursor never passes what was delivered (spec
    /// `deliverySane`). Cursors never move back (`EventLog::ack`).
    pub fn ack(&self, consumer: &str, conn: u64, wid: &str, up_to: i64) -> Result<()> {
        {
            let mut flight = self.dispatch.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            let mine = flight
                .get(consumer)
                .is_some_and(|(c, w, u)| *c == conn && *u == up_to && w == wid);
            if !mine {
                return Ok(());
            }
            flight.remove(consumer);
        }
        if let Err(e) = self.ws_tx_bookkeeping(wid, |tx| self.log.ack(tx, consumer, up_to)) {
            // a workspace deleted since the delivery has no cursor left to move
            if self.state(wid).is_ok_and(|s| s != "deleting") {
                return Err(e);
            }
        }
        self.presence.changed(consumer);
        Ok(())
    }

    /// Bridge `conn` went away: its unacked delivery becomes pending again.
    pub fn dropped(&self, conn: u64) {
        let mut flight = self.dispatch.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        flight.retain(|_, (owner, _, _)| *owner != conn);
    }

    /// Hook delivery: every workspace's pending batch (oldest first, each with its own lines
    /// and meta), acked immediately; nothing while a push bridge is live. One prompt gets all
    /// of it: a user who wrote in three workspaces is not answered over three prompts.
    pub fn claim(&self, consumer: &str) -> Result<Value> {
        if self.presence.live_for_kind(kind_of(consumer)) {
            return Ok(json!({"content": null, "live": true}));
        }
        let batches = self.pending_all(consumer)?;
        if batches.is_empty() {
            return Ok(json!({"content": null}));
        }
        let (mut texts, mut metas, mut seqs) = (Vec::new(), Vec::new(), Vec::new());
        for b in &batches {
            self.ws_tx_bookkeeping(&b.wid, |tx| self.log.ack(tx, consumer, b.up_to))?;
            let (content, meta) = self.format(consumer, b)?;
            texts.push(content);
            metas.push(json!({"workspace_id": b.wid, "meta": meta}));
            // seqs are per workspace: `<wid>:<seq>`
            seqs.extend(b.intentional.iter().map(|e| format!("{}:{}", b.wid, e.seq)));
        }
        self.presence.changed(consumer);
        Ok(json!({"content": texts.join("\n\n"), "batches": metas, "seqs": seqs}))
    }

    /// The presence frame a UI tab gets: who is connected, and `delivered_up_to`, the cursor of
    /// `consumer` in workspace `wid` (the one the tab is subscribed to; seqs are per workspace;
    /// 0 with none).
    pub fn presence_frame(&self, consumer: &str, wid: Option<&str>) -> Result<Value> {
        let mut frame = json!({"kind": "presence"});
        if let (Some(o), Value::Object(s)) = (frame.as_object_mut(), self.presence.snapshot(consumer)) {
            o.extend(s);
        }
        frame["workspace_id"] = json!(wid);
        frame["delivered_up_to"] = match wid {
            Some(w) => json!(self.ws(w, |con| self.log.cursor(con, consumer))?),
            None => json!(0),
        };
        Ok(frame)
    }
}
