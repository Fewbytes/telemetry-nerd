//! The append-only event log (port of `core/events.py`): appends in a transaction, live fan-out
//! after COMMIT, listings per workspace, and the delivery cursors of consumers.

use std::cell::RefCell;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use tokio::sync::broadcast;

use crate::clock::Clock;
use crate::error::Result;

pub const ACTORS: [&str; 4] = ["claude", "user", "system", "code"];

const INTENTIONAL: [&str; 14] = [
    "thread.message",
    "finding.verdict",
    "hypothesis.status_changed",
    "hypothesis.hidden",
    "annotation.created",
    "catalog.claimed",
    "relation.claimed",
    "binding.claimed",
    "catalog.family_confirmed",
    "catalog.family_split",
    "workspace.opened",
    "proposal.decided",
    "lesson.decided",
    "lesson.refuted",
];

const AMBIENT: [&str; 10] = [
    "panel.created",
    "panel.closed",
    "panel.reopened",
    "panel.rescoped",
    "focus.changed",
    "panel.y_view_selected",
    "panel.marginal_set",
    "panel.data_view_selected",
    "workspace.updated",
    "workspace.deleted",
];

/// Only human actions reach Claude; Claude's own actions never echo back.
pub fn classify(actor: &str, kind: &str, payload: &Value) -> &'static str {
    if actor != "user" {
        return "internal";
    }
    if kind == "object.highlighted" {
        let note = payload.get("note").and_then(Value::as_str).unwrap_or("");
        return if note.trim().is_empty() {
            "ambient"
        } else {
            "intentional"
        };
    }
    if INTENTIONAL.contains(&kind) {
        "intentional"
    } else if AMBIENT.contains(&kind) {
        "ambient"
    } else {
        "internal"
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub seq: i64,
    pub ts_ms: i64,
    pub actor: String,
    pub kind: String,
    pub object_id: Option<String>,
    pub klass: String,
    pub payload: Value,
    pub workspace: String,
}

impl Event {
    /// `Event.to_dict()`.
    pub fn to_json(&self) -> Value {
        json!({
            "seq": self.seq,
            "ts_ms": self.ts_ms,
            "actor": self.actor,
            "type": self.kind,
            "object_id": self.object_id,
            "klass": self.klass,
            "payload": self.payload,
            "workspace": self.workspace,
        })
    }
}

const COLS: &str = "seq, ts_ms, actor, type, object_id, klass, payload, workspace";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Event> {
    let payload: String = r.get(6)?;
    Ok(Event {
        seq: r.get(0)?,
        ts_ms: r.get(1)?,
        actor: r.get(2)?,
        kind: r.get(3)?,
        object_id: r.get(4)?,
        klass: r.get(5)?,
        payload: serde_json::from_str(&payload).unwrap_or(Value::Object(Map::new())),
        workspace: r.get(7)?,
    })
}

/// A write transaction on this thread's connection. Events appended in it fan out only after
/// COMMIT (and never on ROLLBACK), as `EventLog.transaction` does.
pub struct Tx<'c> {
    pub con: &'c Connection,
    pending: RefCell<Vec<Event>>,
}

impl std::ops::Deref for Tx<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.con
    }
}

pub struct EventLog {
    clock: Clock,
    live: broadcast::Sender<Value>,
}

impl EventLog {
    pub fn new(clock: Clock) -> EventLog {
        let (live, _) = broadcast::channel(1000);
        EventLog { clock, live }
    }

    /// Run `f` in `BEGIN IMMEDIATE`; on success COMMIT, then fan the appended events out.
    pub fn transaction<R>(&self, con: &Connection, f: impl FnOnce(&Tx<'_>) -> Result<R>) -> Result<R> {
        con.execute_batch("BEGIN IMMEDIATE")?;
        let tx = Tx {
            con,
            pending: RefCell::new(Vec::new()),
        };
        match f(&tx) {
            Ok(r) => {
                con.execute_batch("COMMIT")?;
                for e in tx.pending.into_inner() {
                    let _ = self.live.send(e.to_json());
                }
                Ok(r)
            }
            Err(e) => {
                let _ = con.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    pub fn append(
        &self,
        tx: &Tx<'_>,
        wid: &str,
        actor: &str,
        kind: &str,
        object_id: Option<&str>,
        payload: Value,
    ) -> Result<Event> {
        debug_assert!(ACTORS.contains(&actor), "unknown actor {actor}");
        let klass = classify(actor, kind, &payload);
        let ts = self.clock.now_ms();
        tx.execute(
            "INSERT INTO events (ts_ms, actor, type, object_id, klass, payload, workspace) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![ts, actor, kind, object_id, klass, payload.to_string(), wid],
        )?;
        let e = Event {
            seq: tx.last_insert_rowid(),
            ts_ms: ts,
            actor: actor.into(),
            kind: kind.into(),
            object_id: object_id.map(String::from),
            klass: klass.into(),
            payload,
            workspace: wid.into(),
        };
        tx.pending.borrow_mut().push(e.clone());
        Ok(e)
    }

    pub fn since(&self, con: &Connection, wid: &str, seq: i64, limit: i64) -> Result<Vec<Event>> {
        let mut st = con.prepare(&format!(
            "SELECT {COLS} FROM events WHERE seq > ?1 AND workspace = ?2 ORDER BY seq LIMIT ?3"
        ))?;
        let out = st
            .query_map(params![seq, wid, limit], row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(out)
    }

    /// The workspace's last `limit` events, oldest first.
    pub fn tail(&self, con: &Connection, wid: &str, limit: i64) -> Result<Vec<Event>> {
        let mut st = con.prepare(&format!(
            "SELECT {COLS} FROM events WHERE workspace = ?1 ORDER BY seq DESC LIMIT ?2"
        ))?;
        let mut out: Vec<Event> = st
            .query_map(params![wid, limit], row)?
            .collect::<rusqlite::Result<_>>()?;
        out.reverse();
        Ok(out)
    }

    pub fn last_seq(&self, con: &Connection) -> Result<i64> {
        Ok(con.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?)
    }

    /// Message id -> seq of its `thread.message` event.
    pub fn message_seqs(&self, con: &Connection, wid: &str) -> Result<Vec<(String, i64)>> {
        let mut st = con.prepare(
            "SELECT json_extract(payload, '$.message'), seq FROM events \
             WHERE type = 'thread.message' AND workspace = ?1",
        )?;
        let rows = st
            .query_map([wid], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows.into_iter().filter_map(|(m, s)| m.map(|m| (m, s))).collect())
    }

    /// Every event after `seq` in every workspace (the /ws backlog is global? no: see api).
    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.live.subscribe()
    }

    // channel delivery ------------------------------------------------------------------

    pub fn cursor(&self, con: &Connection, consumer: &str) -> Result<i64> {
        Ok(con
            .query_row("SELECT cursor FROM consumers WHERE name = ?1", [consumer], |r| r.get(0))
            .optional()?
            .unwrap_or(0))
    }

    /// Give a first-seen consumer the kind's max cursor so it only sees new events.
    pub fn seed_consumer(&self, con: &Connection, consumer: &str, kind: &str) -> Result<()> {
        con.execute(
            "INSERT INTO consumers (name, cursor) SELECT ?1, COALESCE(MAX(cursor), 0) FROM consumers \
             WHERE name = ?2 OR name LIKE ?3 ON CONFLICT (name) DO NOTHING",
            params![consumer, kind, format!("{kind}-%")],
        )?;
        Ok(())
    }

    /// (intentional, ambient, up_to): the pending batch past the cursor, without advancing it.
    pub fn peek(&self, con: &Connection, consumer: &str) -> Result<(Vec<Event>, Vec<Event>, i64)> {
        let cursor = self.cursor(con, consumer)?;
        let mut st = con.prepare(&format!(
            "SELECT {COLS} FROM events WHERE seq > ?1 AND klass != 'internal' ORDER BY seq"
        ))?;
        let events: Vec<Event> = st.query_map([cursor], row)?.collect::<rusqlite::Result<_>>()?;
        let intentional: Vec<Event> = events.iter().filter(|e| e.klass == "intentional").cloned().collect();
        let Some(last) = intentional.last() else {
            return Ok((vec![], vec![], cursor));
        };
        let up_to = last.seq;
        let ambient = events
            .into_iter()
            .filter(|e| e.klass == "ambient" && e.seq < up_to)
            .collect();
        Ok((intentional, ambient, up_to))
    }

    /// Mark everything up to `up_to` delivered; never moves the cursor back.
    pub fn ack(&self, con: &Connection, consumer: &str, up_to: i64) -> Result<()> {
        con.execute(
            "INSERT INTO consumers (name, cursor) VALUES (?1, ?2) \
             ON CONFLICT (name) DO UPDATE SET cursor = MAX(cursor, excluded.cursor)",
            params![consumer, up_to],
        )?;
        Ok(())
    }
}
