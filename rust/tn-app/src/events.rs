//! The append-only event logs (port of `core/events.py`): appends in a transaction, live fan-out
//! after COMMIT, listings, and the delivery cursors of consumers.
//!
//! Every workspace file has its own log (`events`, seq per workspace) and its own cursors
//! (`consumers`); `daemon.db` has the global log (registry changes). A [`Tx`] is on one file and
//! knows which workspace that is (None: the global log), so an event can only land in the file
//! the transaction writes, and its fan-out carries the right `workspace_id`.

use std::cell::RefCell;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use tokio::sync::broadcast;

use crate::clock::Clock;
use crate::error::Result;

pub const ACTORS: [&str; 4] = ["claude", "user", "system", "code"];

const INTENTIONAL: [&str; 13] = [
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
    "proposal.decided",
    "lesson.decided",
    "lesson.refuted",
];

const AMBIENT: [&str; 12] = [
    "panel.created",
    "panel.closed",
    "panel.reopened",
    "panel.rescoped",
    "focus.changed",
    "panel.y_view_selected",
    "panel.marginal_set",
    "panel.data_view_selected",
    "workspace.updated",
    "workspace.closed",
    "workspace.reopened",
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
    /// the workspace whose log holds it (None: the global log)
    pub workspace: Option<String>,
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
            "workspace_id": self.workspace,
        })
    }
}

const COLS: &str = "seq, ts_ms, actor, type, object_id, klass, payload";

fn row(wid: &str) -> impl Fn(&rusqlite::Row<'_>) -> rusqlite::Result<Event> + '_ {
    move |r| row_of(r, wid)
}

fn row_of(r: &rusqlite::Row<'_>, wid: &str) -> rusqlite::Result<Event> {
    let payload: String = r.get(6)?;
    Ok(Event {
        seq: r.get(0)?,
        ts_ms: r.get(1)?,
        actor: r.get(2)?,
        kind: r.get(3)?,
        object_id: r.get(4)?,
        klass: r.get(5)?,
        payload: serde_json::from_str(&payload).unwrap_or(Value::Object(Map::new())),
        workspace: Some(wid.to_string()),
    })
}

/// A write transaction on this thread's connection. Events appended in it fan out only after
/// COMMIT (and never on ROLLBACK), as `EventLog.transaction` does.
pub struct Tx<'c> {
    pub con: &'c Connection,
    /// the workspace whose file this is (None: daemon.db)
    wid: Option<String>,
    pending: RefCell<Vec<Event>>,
}

impl Tx<'_> {
    /// The workspace this transaction writes (panics on a daemon.db transaction: a caller that
    /// needs a workspace must be in one).
    pub fn wid(&self) -> &str {
        self.wid
            .as_deref()
            .expect("a workspace transaction (this one is on daemon.db)")
    }

    pub fn workspace(&self) -> Option<&str> {
        self.wid.as_deref()
    }
}

thread_local! {
    /// Write transactions open on this thread: one at a time (a second, on another file, would
    /// wait on the first's lock of the shared daemon.db and time out).
    static OPEN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct Open;

impl Open {
    fn enter() -> Open {
        let n = OPEN.with(|o| o.replace(o.get() + 1));
        debug_assert_eq!(n, 0, "a write transaction inside another one");
        Open
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        OPEN.with(|o| o.set(o.get().saturating_sub(1)));
    }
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

    /// Run `f` in `BEGIN IMMEDIATE` on `con` (workspace `wid`'s file, or daemon.db for None);
    /// on success COMMIT, then fan the appended events out.
    pub fn transaction<R>(
        &self,
        con: &Connection,
        wid: Option<&str>,
        f: impl FnOnce(&Tx<'_>) -> Result<R>,
    ) -> Result<R> {
        let _open = Open::enter();
        con.execute_batch("BEGIN IMMEDIATE")?;
        let tx = Tx {
            con,
            wid: wid.map(String::from),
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

    /// Append to the log of the file `tx` writes. In a workspace, the datasets the event names
    /// (its object, ids in its payload) are recorded as that workspace's references.
    pub fn append(
        &self,
        tx: &Tx<'_>,
        actor: &str,
        kind: &str,
        object_id: Option<&str>,
        payload: Value,
    ) -> Result<Event> {
        debug_assert!(ACTORS.contains(&actor), "unknown actor {actor}");
        let klass = classify(actor, kind, &payload);
        let ts = self.clock.now_ms();
        tx.execute(
            "INSERT INTO main.events (ts_ms, actor, type, object_id, klass, payload) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![ts, actor, kind, object_id, klass, payload.to_string()],
        )?;
        let seq = tx.last_insert_rowid();
        if tx.wid.is_some() {
            let by = format!("event:{seq}");
            if let Some(o) = object_id {
                crate::refs::record(tx, &by, &Value::String(o.to_string()))?;
            }
            crate::refs::record(tx, &by, &payload)?;
        }
        let e = Event {
            seq,
            ts_ms: ts,
            actor: actor.into(),
            kind: kind.into(),
            object_id: object_id.map(String::from),
            klass: klass.into(),
            payload,
            workspace: tx.wid.clone(),
        };
        tx.pending.borrow_mut().push(e.clone());
        Ok(e)
    }

    /// Workspace `wid`'s events after `seq` (`con` is on its file).
    pub fn since(&self, con: &Connection, wid: &str, seq: i64, limit: i64) -> Result<Vec<Event>> {
        let mut st = con.prepare(&format!(
            "SELECT {COLS} FROM main.events WHERE seq > ?1 ORDER BY seq LIMIT ?2"
        ))?;
        let out = st
            .query_map(params![seq, limit], row(wid))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(out)
    }

    /// Workspace `wid`'s last `limit` events, oldest first.
    pub fn tail(&self, con: &Connection, wid: &str, limit: i64) -> Result<Vec<Event>> {
        let mut st = con.prepare(&format!("SELECT {COLS} FROM main.events ORDER BY seq DESC LIMIT ?1"))?;
        let mut out: Vec<Event> = st
            .query_map(params![limit], row(wid))?
            .collect::<rusqlite::Result<_>>()?;
        out.reverse();
        Ok(out)
    }

    /// The last seq of the log of the file `con` is on.
    pub fn last_seq(&self, con: &Connection) -> Result<i64> {
        Ok(con.query_row("SELECT COALESCE(MAX(seq), 0) FROM main.events", [], |r| r.get(0))?)
    }

    /// Message id -> seq of its `thread.message` event.
    pub fn message_seqs(&self, con: &Connection) -> Result<Vec<(String, i64)>> {
        let mut st = con
            .prepare("SELECT json_extract(payload, '$.message'), seq FROM main.events WHERE type = 'thread.message'")?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows.into_iter().filter_map(|(m, s)| m.map(|m| (m, s))).collect())
    }

    /// Every event appended from now on, in every workspace and the global log (each tagged
    /// with its `workspace_id`).
    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.live.subscribe()
    }

    // channel delivery: cursors per (consumer, workspace), in the workspace's file ----------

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
    pub fn peek(&self, con: &Connection, wid: &str, consumer: &str) -> Result<(Vec<Event>, Vec<Event>, i64)> {
        let cursor = self.cursor(con, consumer)?;
        let mut st = con.prepare(&format!(
            "SELECT {COLS} FROM main.events WHERE seq > ?1 AND klass != 'internal' ORDER BY seq"
        ))?;
        let events: Vec<Event> = st.query_map([cursor], row(wid))?.collect::<rusqlite::Result<_>>()?;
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
