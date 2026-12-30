//! Delivery of user messages to agent sessions (port of `channel/dispatch.py`; design section 9).
//!
//! A message (an intentional event) is for the online agents bound to its workspace when it was
//! sent: each gets it once (a `deliveries` row per recipient, in the workspace's file). With no
//! online agent bound there it is the pool's: whoever claims it first gets it (an agent bound
//! there, or any while no online agent is). An agent never gets a workspace's messages while
//! other online agents are bound to it and it is not. A message nobody got whose recipients have
//! all left or gone offline is the pool's too (derived when a batch is decided, so a session
//! that ends, or a daemon restart, needs no write). Online: a bridge connected (presence).
//! Agents are named by `X-TN-Agent` (`claude-<session>`, `pi-<session>`), the same id as their
//! delivery consumer; unnamed MCP sessions receive nothing ([`receives`]).
//!
//! Two paths: push (`deliver` frames on `/ws/bridge` to a `channel`-mode bridge, the pi
//! extension; one batch in flight per consumer, acked by the bridge) and hook (`claim` takes at
//! once; Claude Code's UserPromptSubmit hook), refused while a push bridge of the same kind is
//! live. A batch is decided when it is sent: its ack takes what it holds, and while it is in
//! flight its pool messages are offered to nobody else (a dropped bridge frees them). The spec
//! is `specs/workspaces.qnt` (`deliver`, `ack`, invariants 14-17).
//!
//! Deliveries stay global (the user talks to Claude from any workspace), but a batch holds one
//! workspace's events: the workspace whose oldest pending event is oldest goes first. Its `meta`
//! names it, and its text starts with `[<title> (<wid>)]` when it is not the session's binding.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use serde_json::{Value, json};

use crate::app::App;
use crate::describe::format_channel;
use crate::error::Result;
use crate::events::{Event, receives};
use crate::presence::kind_of;

#[derive(Default)]
pub struct Dispatch {
    /// held while a delivery is decided and taken, and while a binding changes
    /// (`workspaces::bind`): who a message goes to never changes under a claim
    gate: Mutex<()>,
    /// consumer -> its unacked delivery
    in_flight: Mutex<HashMap<String, Flight>>,
    /// consumers [`App::warn_untied`] warned about
    warned: Mutex<std::collections::HashSet<String>>,
}

impl Dispatch {
    pub(crate) fn gate(&self) -> MutexGuard<'_, ()> {
        self.gate.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn flights(&self) -> MutexGuard<'_, HashMap<String, Flight>> {
        self.in_flight.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct Flight {
    conn: u64,
    wid: String,
    up_to: i64,
    bound: bool,
    own: Vec<i64>,
    pool: Vec<i64>,
}

/// One workspace's pending batch.
struct Batch {
    wid: String,
    title: String,
    bound: bool,
    intentional: Vec<Event>,
    ambient: Vec<Event>,
    up_to: i64,
    own: Vec<i64>,
    pool: Vec<i64>,
}

impl App {
    /// Every pending batch of `consumer` over every open or closed workspace, the workspace
    /// whose oldest pending event is oldest first. Call with the gate held.
    fn pending_all(&self, consumer: &str) -> Result<Vec<Batch>> {
        let bound = if receives(consumer) {
            crate::workspaces::bound_of(self, consumer)?
        } else {
            None
        };
        // workspace -> the online agents bound to it (who its messages go to)
        let online = self.presence.online().all();
        let mut holders: HashMap<String, Vec<String>> = HashMap::new();
        for (w, a) in self.global(|con| {
            let mut st = con.prepare(&format!(
                "SELECT workspace, agent FROM bindings WHERE {}",
                crate::events::RECEIVES_SQL
            ))?;
            let out: Vec<(String, String)> = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(out)
        })? {
            if online.contains(&a) {
                holders.entry(w).or_default().push(a);
            }
        }
        let mut reserved: HashMap<String, Vec<i64>> = HashMap::new();
        for (c, f) in self.dispatch.flights().iter() {
            if c != consumer {
                reserved.entry(f.wid.clone()).or_default().extend(&f.pool);
            }
        }
        let mut out: Vec<Batch> = Vec::new();
        for r in self.global(crate::workspaces::all)? {
            let here = bound.as_deref() == Some(r.id.as_str());
            let none = Vec::new();
            let live = holders.get(r.id.as_str()).unwrap_or(&none);
            let pool = here || live.is_empty();
            if !here && !pool {
                continue; // other online agents are bound to it and this agent is not
            }
            let nil = Vec::new();
            let held = reserved.get(r.id.as_str()).unwrap_or(&nil);
            let p = self.ws(&r.id, |con| {
                self.log.pending(con, &r.id, consumer, here, pool, live, held)
            })?;
            if p.intentional.is_empty() {
                continue;
            }
            out.push(Batch {
                wid: r.id.into_string(),
                title: r.title,
                bound: here,
                intentional: p.intentional,
                ambient: p.ambient,
                up_to: p.up_to,
                own: p.own,
                pool: p.pool,
            });
        }
        out.sort_by_key(|b| b.intentional[0].ts_ms);
        Ok(out)
    }

    /// `consumer` got batch `b`.
    fn take(&self, consumer: &str, wid: &str, bound: bool, own: &[i64], pool: &[i64], up_to: i64) -> Result<()> {
        self.ws_tx_bookkeeping(wid, |tx| self.log.take(tx, consumer, bound, own, pool, up_to))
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
        let _gate = self.dispatch.gate();
        if self.dispatch.flights().contains_key(consumer) {
            return Ok(None);
        }
        let Some(b) = self.pending_all(consumer)?.into_iter().next() else {
            return Ok(None);
        };
        let (content, meta) = self.format(consumer, &b)?;
        let frame = json!({
            "type": "deliver", "workspace_id": b.wid, "up_to": b.up_to, "content": content, "meta": meta,
        });
        self.dispatch.flights().insert(
            consumer.to_string(),
            Flight {
                conn,
                wid: b.wid,
                up_to: b.up_to,
                bound: b.bound,
                own: b.own,
                pool: b.pool,
            },
        );
        Ok(Some(frame))
    }

    /// Bridge `conn` acked its delivery: `{workspace_id, up_to}` (design section 9). Only the
    /// delivery in flight on `conn` is acked, and it takes what it held (decided when it was
    /// sent); any other ack (stale, of another workspace or another seq) takes nothing.
    pub fn ack(&self, consumer: &str, conn: u64, wid: &str, up_to: i64) -> Result<()> {
        let _gate = self.dispatch.gate();
        let f = {
            let mut flight = self.dispatch.flights();
            let mine = flight
                .get(consumer)
                .is_some_and(|f| f.conn == conn && f.up_to == up_to && f.wid == wid);
            if !mine {
                return Ok(());
            }
            flight.remove(consumer)
        };
        let Some(f) = f else { return Ok(()) };
        if let Err(e) = self.take(consumer, wid, f.bound, &f.own, &f.pool, up_to) {
            // a workspace deleted since the delivery has nothing left to take
            if self.state(wid).is_ok_and(|s| s != "deleting") {
                return Err(e);
            }
        }
        self.presence.changed(consumer);
        Ok(())
    }

    /// Bridge `conn` went away: its unacked delivery becomes pending again.
    pub fn dropped(&self, conn: u64) {
        self.dispatch.flights().retain(|_, f| f.conn != conn);
    }

    /// Hook delivery: every workspace's pending batch (oldest first, each with its own lines
    /// and meta), taken immediately; nothing while a push bridge is live. One prompt gets all
    /// of it: a user who wrote in three workspaces is not answered over three prompts.
    pub fn claim(&self, consumer: &str) -> Result<Value> {
        if self.presence.live_for_kind(kind_of(consumer)) {
            return Ok(json!({"content": null, "live": true}));
        }
        if consumer == crate::events::POOL {
            return Err(crate::AppError::invalid("consumer `*` is reserved (the unowned pool)"));
        }
        self.warn_untied(consumer);
        let _gate = self.dispatch.gate();
        let batches = self.pending_all(consumer)?;
        if batches.is_empty() {
            return Ok(json!({"content": null}));
        }
        let (mut texts, mut metas, mut seqs) = (Vec::new(), Vec::new(), Vec::new());
        for b in &batches {
            self.take(consumer, &b.wid, b.bound, &b.own, &b.pool, b.up_to)?;
            let (content, meta) = self.format(consumer, b)?;
            texts.push(content);
            metas.push(json!({"workspace_id": b.wid, "meta": meta}));
            // seqs are per workspace: `<wid>:<seq>`
            seqs.extend(b.intentional.iter().map(|e| format!("{}:{}", b.wid, e.seq)));
        }
        self.presence.changed(consumer);
        Ok(json!({"content": texts.join("\n\n"), "batches": metas, "seqs": seqs}))
    }

    /// A Claude Code hook claims as `claude-<session>` while no bridge of that name is online but
    /// a bare `claude` one is: the session's MCP server did not get its session id (no
    /// `CLAUDE_CODE_SESSION_ID` in its environment), so its calls bind an unnamed agent and this
    /// consumer is never a recipient (its messages come from the pool only). Logged once per
    /// consumer: the mismatch would otherwise be silent.
    fn warn_untied(&self, consumer: &str) {
        if !consumer.starts_with("claude-") || self.presence.online().contains(consumer) {
            return;
        }
        if !self.presence.online().contains("claude") {
            return;
        }
        if self
            .dispatch
            .warned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(consumer.to_string())
        {
            tracing::warn!(
                "hook claim from {consumer}, but its session's bridge connected as `claude` (no \
                 CLAUDE_CODE_SESSION_ID in the MCP server's environment?): its MCP calls are not \
                 tied to it, so it gets only the pool's messages (design section 9)"
            );
        }
    }

    /// The presence frame a UI tab gets: who is connected (`consumer`'s status, the sessions),
    /// and for workspace `wid` (the one the tab is subscribed to; seqs are per workspace):
    /// `bound`, the online agents its messages go to (none: the pool; a session that ended is
    /// not waited on), `delivered_up_to`, the last
    /// message any agent got, and `undelivered`, the messages up to it none did. A message is
    /// delivered once one session has it (with several bound, the first to take it marks it:
    /// a session that never claims, say one that ended, does not hold it back).
    pub fn presence_frame(&self, consumer: &str, wid: Option<&str>) -> Result<Value> {
        let mut frame = json!({"kind": "presence"});
        if let (Some(o), Value::Object(s)) = (frame.as_object_mut(), self.presence.snapshot(consumer)) {
            o.extend(s);
        }
        frame["workspace_id"] = json!(wid);
        let (up_to, undelivered, bound) = match wid {
            Some(w) => {
                let (up, und) = self.ws(w, |con| self.log.delivered(con))?;
                (up, und, crate::workspaces::recipients(self, w)?)
            }
            None => (0, vec![], vec![]),
        };
        frame["delivered_up_to"] = json!(up_to);
        frame["undelivered"] = json!(undelivered);
        frame["bound"] = json!(bound);
        Ok(frame)
    }
}
