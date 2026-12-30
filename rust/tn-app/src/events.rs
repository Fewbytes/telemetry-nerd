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

/// The unowned pool's name in `deliveries` and `consumers`.
pub const POOL: &str = "*";

/// Whether `agent` receives deliveries: an agent that named itself (`X-TN-Agent`, the hook's and
/// the bridge's consumer id). The fallbacks for an unnamed MCP session (`mcp-<id>`) and stdio
/// (`local`, tn-mcp's LOCAL_AGENT) can never claim, so they own no workspace's messages.
pub fn receives(agent: &str) -> bool {
    !agent.is_empty() && agent != POOL && agent != "local" && !agent.starts_with("mcp-")
}

/// [`receives`] over a column named `agent`.
pub const RECEIVES_SQL: &str = "agent <> '' AND agent <> '*' AND agent <> 'local' AND agent NOT LIKE 'mcp-%'";

/// [`EventLog::pending`]: one workspace's batch for an agent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pending {
    pub intentional: Vec<Event>,
    pub ambient: Vec<Event>,
    /// the last message's seq (the context cursor's when there is none)
    pub up_to: i64,
    /// seqs of the agent's own messages, and of the pool's
    pub own: Vec<i64>,
    pub pool: Vec<i64>,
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
    /// who is online (presence): a message's recipients are the online agents bound to its
    /// workspace
    online: crate::presence::Online,
}

impl EventLog {
    /// A log nobody is online for (every message is the pool's).
    pub fn new(clock: Clock) -> EventLog {
        EventLog::with_online(clock, Default::default())
    }

    pub fn with_online(clock: Clock, online: crate::presence::Online) -> EventLog {
        let (live, _) = broadcast::channel(1000);
        EventLog { clock, live, online }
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
        if let (Some(w), "intentional") = (tx.wid.as_deref(), klass) {
            // a message is for the online agents bound to its workspace now, else for the pool
            let mut st = tx.prepare(&format!(
                "SELECT agent FROM daemon.bindings WHERE workspace = ?1 AND {RECEIVES_SQL} ORDER BY agent"
            ))?;
            let bound: Vec<String> = st.query_map([w], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            drop(st);
            let to: Vec<&String> = bound.iter().filter(|a| self.online.contains(a)).collect();
            for a in &to {
                tx.execute("INSERT INTO deliveries (seq, agent) VALUES (?1, ?2)", params![seq, a])?;
            }
            if to.is_empty() {
                tx.execute("INSERT INTO deliveries (seq, agent) VALUES (?1, '*')", [seq])?;
            }
        }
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

    // channel delivery (design section 9), in the workspace's file: `deliveries` rows (who each
    // message is for, who got it) and context cursors per (agent, workspace) ------------------

    /// How far `agent`'s context (the ambient events a batch carries) went here (0 with no row).
    pub fn cursor(&self, con: &Connection, agent: &str) -> Result<i64> {
        Ok(con
            .query_row("SELECT cursor FROM consumers WHERE name = ?1", [agent], |r| r.get(0))
            .optional()?
            .unwrap_or(0))
    }

    /// Move `agent`'s context cursor up to `up_to`; never back.
    pub fn ack(&self, con: &Connection, agent: &str, up_to: i64) -> Result<()> {
        con.execute(
            "INSERT INTO consumers (name, cursor) VALUES (?1, ?2) \
             ON CONFLICT (name) DO UPDATE SET cursor = MAX(cursor, excluded.cursor)",
            params![agent, up_to],
        )?;
        Ok(())
    }

    /// What `agent` gets here now: its own messages when `bound` to this workspace (it was a
    /// recipient), and the pool's when `pool` (it is bound here, or no online agent is), except
    /// `reserved` (pool messages in flight to another agent). A message is the pool's when it
    /// was sent to nobody, or when nobody got it and none of its recipients is in `holders` (the
    /// online agents bound here): each left or went offline. The ambient events since its
    /// context cursor (the pool's when not bound) come along, up to the last message.
    #[allow(clippy::too_many_arguments)]
    pub fn pending(
        &self,
        con: &Connection,
        wid: &str,
        agent: &str,
        bound: bool,
        pool: bool,
        holders: &[String],
        reserved: &[i64],
    ) -> Result<Pending> {
        let own: Vec<i64> = if bound {
            let mut st =
                con.prepare("SELECT seq FROM deliveries WHERE delivered_ms IS NULL AND agent = ?1 ORDER BY seq")?;
            st.query_map([agent], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        } else {
            Vec::new()
        };
        let pooled: Vec<i64> = if pool {
            let mut st = con.prepare(
                "SELECT seq FROM deliveries GROUP BY seq \
                 HAVING COUNT(delivered_ms) = 0 \
                 AND SUM(agent IN (SELECT value FROM json_each(?1))) = 0 ORDER BY seq",
            )?;
            let held = serde_json::to_string(holders).unwrap_or_else(|_| "[]".into());
            let all: Vec<i64> = st.query_map([held], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            all.into_iter()
                .filter(|s| !own.contains(s) && !reserved.contains(s))
                .collect()
        } else {
            Vec::new()
        };
        let own: Vec<i64> = own.into_iter().filter(|s| !reserved.contains(s)).collect();
        let context = if bound { agent } else { POOL };
        let cursor = self.cursor(con, context)?;
        let mut out = Pending {
            own,
            pool: pooled,
            ..Pending::default()
        };
        let mut seqs: Vec<i64> = out.own.iter().chain(&out.pool).copied().collect();
        seqs.sort_unstable();
        let Some(&up_to) = seqs.last() else {
            out.up_to = cursor;
            return Ok(out);
        };
        out.up_to = up_to;
        let mut st = con.prepare(&format!(
            "SELECT {COLS} FROM main.events WHERE (klass = 'intentional' AND seq IN (SELECT value FROM json_each(?1))) \
             OR (klass = 'ambient' AND seq > ?2 AND seq < ?3) ORDER BY seq"
        ))?;
        let list = serde_json::to_string(&seqs).unwrap_or_else(|_| "[]".into());
        for e in st.query_map(params![list, cursor, up_to], row(wid))? {
            let e = e?;
            if e.klass == "intentional" {
                out.intentional.push(e);
            } else {
                out.ambient.push(e);
            }
        }
        Ok(out)
    }

    /// `agent` got `own` (its rows) and `pool` (the pool's: every other pending row of those
    /// goes, and the message becomes `agent`'s); its context cursor (the pool's when not
    /// `bound`) moves to `up_to`.
    pub fn take(&self, tx: &Tx<'_>, agent: &str, bound: bool, own: &[i64], pool: &[i64], up_to: i64) -> Result<()> {
        let now = self.clock.now_ms();
        for s in own {
            tx.execute(
                "UPDATE deliveries SET delivered_ms = ?3 WHERE seq = ?1 AND agent = ?2 AND delivered_ms IS NULL",
                params![s, agent, now],
            )?;
            tx.execute("DELETE FROM deliveries WHERE seq = ?1 AND agent = '*'", [s])?;
        }
        for s in pool {
            tx.execute("DELETE FROM deliveries WHERE seq = ?1 AND delivered_ms IS NULL", [s])?;
            tx.execute(
                "INSERT INTO deliveries (seq, agent, delivered_ms) VALUES (?1, ?2, ?3) \
                 ON CONFLICT (seq, agent) DO UPDATE SET delivered_ms = excluded.delivered_ms",
                params![s, agent, now],
            )?;
        }
        self.ack(tx, if bound { agent } else { POOL }, up_to)
    }

    /// (`delivered_up_to`, `undelivered`): the last message any agent got, and the messages up to
    /// it that none did (yet). The UI shows a message delivered once one session has it.
    pub fn delivered(&self, con: &Connection) -> Result<(i64, Vec<i64>)> {
        let up: i64 = con.query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM deliveries WHERE delivered_ms IS NOT NULL",
            [],
            |r| r.get(0),
        )?;
        let mut st = con.prepare(
            "SELECT e.seq FROM main.events e WHERE e.klass = 'intentional' AND e.seq <= ?1 \
             AND NOT EXISTS (SELECT 1 FROM deliveries d WHERE d.seq = e.seq AND d.delivered_ms IS NOT NULL) \
             ORDER BY e.seq DESC LIMIT 500",
        )?;
        let mut out: Vec<i64> = st.query_map([up], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        out.reverse();
        Ok((up, out))
    }
}
