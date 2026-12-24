//! Delivery of pending UI events to sessions (port of `channel/dispatch.py`). Two paths share one
//! cursor per consumer: push (`deliver` frames on `/ws/bridge` to a `channel`-mode bridge, the pi
//! extension; acked by the bridge) and hook (`claim` peeks and acks at once; Claude Code's
//! UserPromptSubmit hook), refused while a push bridge of the same kind is live.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::{Value, json};

use crate::app::App;
use crate::describe::format_channel;
use crate::error::Result;
use crate::presence::kind_of;

#[derive(Default)]
pub struct Dispatch {
    in_flight: Mutex<HashMap<String, (u64, i64)>>,
}

impl App {
    /// The `deliver` frame for bridge `conn`, or None when it should get nothing now.
    pub fn next_delivery(&self, consumer: &str, conn: u64) -> Result<Option<Value>> {
        if self.presence.deliverer(consumer) != Some(conn) {
            return Ok(None);
        }
        let mut flight = self.dispatch.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        if flight.contains_key(consumer) {
            return Ok(None);
        }
        let (intentional, ambient, up_to) = self.with(|con| {
            self.log.seed_consumer(con, consumer, kind_of(consumer))?;
            self.log.peek(con, consumer)
        })?;
        if intentional.is_empty() {
            return Ok(None);
        }
        let (content, meta) = format_channel(&intentional, &ambient);
        flight.insert(consumer.to_string(), (conn, up_to));
        Ok(Some(
            json!({"type": "deliver", "up_to": up_to, "content": content, "meta": meta}),
        ))
    }

    pub fn ack(&self, consumer: &str, conn: u64, up_to: i64) -> Result<()> {
        {
            let mut flight = self.dispatch.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            if flight.get(consumer) == Some(&(conn, up_to)) {
                flight.remove(consumer);
            }
        }
        self.with(|con| self.log.ack(con, consumer, up_to))?;
        self.presence.changed(consumer);
        Ok(())
    }

    /// Bridge `conn` went away: its unacked delivery becomes pending again.
    pub fn dropped(&self, conn: u64) {
        let mut flight = self.dispatch.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        flight.retain(|_, (owner, _)| *owner != conn);
    }

    /// Hook delivery: the pending batch, acked immediately; nothing while a push bridge is live.
    pub fn claim(&self, consumer: &str) -> Result<Value> {
        if self.presence.live_for_kind(kind_of(consumer)) {
            return Ok(json!({"content": null, "live": true}));
        }
        let (intentional, ambient) = self.tx(|tx| {
            self.log.seed_consumer(tx, consumer, kind_of(consumer))?;
            let (i, a, up_to) = self.log.peek(tx, consumer)?;
            if !i.is_empty() {
                self.log.ack(tx, consumer, up_to)?;
            }
            Ok((i, a))
        })?;
        if intentional.is_empty() {
            return Ok(json!({"content": null}));
        }
        self.presence.changed(consumer);
        let (content, meta) = format_channel(&intentional, &ambient);
        Ok(json!({"content": content, "meta": meta, "seqs": intentional.iter().map(|e| e.seq).collect::<Vec<_>>()}))
    }

    pub fn presence_frame(&self, consumer: &str) -> Result<Value> {
        let mut frame = json!({"kind": "presence"});
        if let (Some(o), Value::Object(s)) = (frame.as_object_mut(), self.presence.snapshot(consumer)) {
            o.extend(s);
        }
        frame["delivered_up_to"] = json!(self.with(|con| self.log.cursor(con, consumer))?);
        Ok(frame)
    }
}
