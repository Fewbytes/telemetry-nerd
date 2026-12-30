//! Workspaces (design-docs/workspace-scoping.md): the registry in daemon.db (state open, closed
//! or deleting), agent bindings, create / switch / update / close / reopen / delete / promote,
//! startup recovery, and the reads Claude and the UI get (brief, activity, snapshot).
//!
//! There is no daemon-wide current workspace. An agent session has a binding (keyed by its
//! agent id, kept in daemon.db, so it survives reconnects and restarts); `workspace_switch`
//! changes only the caller's. Every operation names the workspace it acts on.
//!
//! No operation spans two files in one transaction (SQLite does not make that atomic). Create
//! writes the file, then the registry row; delete marks the row `deleting`, stops the kernel,
//! removes the directory, then the row; [`recover`] completes or undoes either at startup.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use tn_sources::spec::{self, issues_text};

use crate::app::App;
use crate::describe::describe_event;
use crate::error::{AppError, Result};
use crate::events::Tx;
use crate::objects;
use crate::panels::{self, Panel};
use crate::pyjson;

pub const CHARTS_TITLE: &str = "Charts";
pub const TITLE_MAX: usize = 120;
pub const QUESTION_MAX: usize = 500;
pub const OPEN_THREADS_SHOWN: usize = 10;
/// `workspace_get`'s cap: on a busy investigation (70 items, typed ids) it lists 44 of them; 4096 listed 28.
pub const BRIEF_BUDGET_BYTES: usize = 6144;
pub const CITED_SHOWN: usize = 10;
pub const DEFAULT_HIGHLIGHT_TTL_MS: i64 = 300_000;
/// A workspace directory with no registry row is removed at startup once it is this old (a
/// create that crashed between the file and the row; a younger one may be a create in flight).
pub const ORPHAN_AGE_MS: u128 = 60_000;

const OPEN_THREADS: &str = "SELECT t.id FROM objects t WHERE t.kind = 'thread' AND t.deleted = 0 \
     AND (SELECT json_extract(m.data, '$.author') FROM objects m \
     WHERE m.kind = 'message' AND m.anchor = t.id \
     ORDER BY m.created_at_ms DESC, m.id DESC \
     LIMIT 1) = 'user' \
     ORDER BY t.created_at_ms DESC, t.id DESC";

/// `con` is on the workspace's file.
pub fn open_thread_ids(con: &Connection) -> Result<Vec<String>> {
    let mut st = con.prepare(OPEN_THREADS)?;
    let out = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(out)
}

/// Python `len(str)`: code points.
fn chars(s: &str) -> usize {
    s.chars().count()
}

/// Python `s[:n]` on code points.
pub fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn valid_title(title: &str) -> Result<String> {
    let t = title.trim();
    if t.is_empty() {
        return Err(AppError::invalid("workspace title must not be blank"));
    }
    if chars(t) > TITLE_MAX {
        return Err(AppError::invalid(format!(
            "workspace title is {} characters; the limit is {TITLE_MAX}",
            chars(t)
        )));
    }
    Ok(t.to_string())
}

fn valid_question(q: Option<&str>) -> Result<Option<String>> {
    let q = q.unwrap_or("").trim();
    if chars(q) > QUESTION_MAX {
        return Err(AppError::invalid(format!(
            "workspace question is {} characters; the limit is {QUESTION_MAX}",
            chars(q)
        )));
    }
    Ok(if q.is_empty() { None } else { Some(q.to_string()) })
}

// the registry --------------------------------------------------------------------------

/// A registry row (daemon.db `workspaces`).
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: tn_model::ids::WorkspaceId,
    pub title: String,
    pub question: Option<String>,
    pub kind: String,
    pub state: String,
    pub created_at_ms: i64,
    pub last_used_ms: i64,
}

const COLS: &str = "id, title, question, kind, state, created_at_ms, last_used_ms";

fn raw(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let id: String = r.get(0)?;
    let id = tn_model::ids::WorkspaceId::parse(&id)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))?;
    Ok(Row {
        id,
        title: r.get(1)?,
        question: r.get(2)?,
        kind: r.get(3)?,
        state: r.get(4)?,
        created_at_ms: r.get(5)?,
        last_used_ms: r.get(6)?,
    })
}

/// `wid`'s registry row (`con`: daemon.db, or a workspace file, which ATTACHes it). A workspace
/// being deleted is not found.
pub fn row(con: &Connection, wid: &str) -> Result<Row> {
    con.query_row(
        &format!("SELECT {COLS} FROM workspaces WHERE id = ?1 AND state != 'deleting'"),
        [wid],
        raw,
    )
    .optional()?
    .ok_or_else(|| AppError::not_found(format!("workspace {wid} not found")))
}

fn rows(con: &Connection, wh: &str) -> Result<Vec<Row>> {
    let mut st = con.prepare(&format!("SELECT {COLS} FROM workspaces {wh} ORDER BY rowid"))?;
    let out = st.query_map([], raw)?.collect::<rusqlite::Result<_>>()?;
    Ok(out)
}

/// Every workspace that is not being deleted (open and closed).
pub fn all(con: &Connection) -> Result<Vec<Row>> {
    rows(con, "WHERE state != 'deleting'")
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceInfo {
    pub id: String,
    pub title: String,
    pub question: Option<String>,
    pub created_at_ms: i64,
    pub last_used_ms: i64,
    pub closed: bool,
    pub last_activity_ms: i64,
    pub kind: String,
    /// panels, hypotheses, findings, open_threads (in that order)
    pub counts: Vec<(&'static str, i64)>,
}

impl WorkspaceInfo {
    pub fn counts_json(&self) -> Value {
        Value::Object(self.counts.iter().map(|(k, n)| (k.to_string(), json!(n))).collect())
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "title": self.title,
            "question": self.question,
            "created_at_ms": self.created_at_ms,
            "last_used_ms": self.last_used_ms,
            "closed": self.closed,
            "last_activity_ms": self.last_activity_ms,
            "kind": self.kind,
            "counts": self.counts_json(),
        })
    }
}

/// The registry row plus what its file says (counts, last activity).
fn info(app: &App, r: Row) -> Result<WorkspaceInfo> {
    let (counts, last) = app.ws(&r.id, |con| {
        let one = |sql: &str| -> Result<i64> { Ok(con.query_row(sql, [], |x| x.get(0))?) };
        let panels = one("SELECT COUNT(*) FROM panels WHERE closed = 0")?;
        let hyps = one("SELECT COUNT(*) FROM objects WHERE kind = 'hypothesis' AND deleted = 0")?;
        let finds = one("SELECT COUNT(*) FROM objects WHERE kind = 'finding' AND deleted = 0")?;
        let threads = open_thread_ids(con)?.len() as i64;
        let last: Option<i64> = con.query_row("SELECT MAX(ts_ms) FROM main.events", [], |x| x.get(0))?;
        Ok((
            vec![
                ("panels", panels),
                ("hypotheses", hyps),
                ("findings", finds),
                ("open_threads", threads),
            ],
            last.unwrap_or(0),
        ))
    })?;
    Ok(WorkspaceInfo {
        closed: r.state == "closed",
        id: r.id.into_string(),
        title: r.title,
        question: r.question,
        created_at_ms: r.created_at_ms,
        last_used_ms: r.last_used_ms,
        kind: r.kind,
        last_activity_ms: last,
        counts,
    })
}

pub fn get(app: &App, con: &Connection, wid: &str) -> Result<WorkspaceInfo> {
    info(app, row(con, wid)?)
}

/// Open workspaces (and closed ones with `include_closed`), most recently used first.
pub fn list(app: &App, con: &Connection, include_closed: bool) -> Result<Vec<WorkspaceInfo>> {
    let wh = if include_closed {
        "WHERE state != 'deleting'"
    } else {
        "WHERE state = 'open'"
    };
    let mut infos = rows(con, wh)?
        .into_iter()
        .map(|r| info(app, r))
        .collect::<Result<Vec<_>>>()?;
    // stable, newest first: ties keep table order
    infos.sort_by(|a, b| {
        let ka = a.last_activity_ms.max(a.last_used_ms);
        let kb = b.last_activity_ms.max(b.last_used_ms);
        kb.cmp(&ka)
    });
    Ok(infos)
}

/// Mark `wid` used now (created, bound or written to): it becomes the most recently used, even
/// under a frozen clock (one past the newest).
pub fn touch(con: &Connection, wid: &str, now: i64) -> Result<()> {
    con.execute(
        "WITH o(m) AS (SELECT COALESCE(MAX(last_used_ms), -1) FROM workspaces WHERE id != ?1) \
         UPDATE workspaces SET last_used_ms = MAX(?2, (SELECT m FROM o) + 1) \
         WHERE id = ?1 AND (last_used_ms < ?2 OR last_used_ms <= (SELECT m FROM o))",
        params![wid, now],
    )?;
    Ok(())
}

/// The most recently used open investigation.
pub fn most_recent(con: &Connection) -> Result<Option<String>> {
    Ok(con
        .query_row(
            "SELECT id FROM workspaces WHERE kind = 'investigation' AND state = 'open' \
             ORDER BY last_used_ms DESC, rowid DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?)
}

/// Create a workspace: its file and schema first, then its registry row (a crash in between
/// leaves a directory with no row, which [`recover`] removes).
fn create(app: &App, title: &str, question: Option<&str>, kind: &str) -> Result<Row> {
    let (title, question) = (valid_title(title)?, valid_question(question)?);
    let wid = app.mint(tn_model::ids::Kind::Workspace);
    tn_store::workspace_db::create(&app.workspace_file(&wid))?;
    let now = app.now_ms();
    app.global(|con| {
        con.execute(
            "INSERT INTO workspaces (id, title, question, kind, created_at_ms, last_used_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![wid, title, question, kind, now],
        )?;
        touch(con, &wid, now)?;
        row(con, &wid)
    })
}

/// The one persistent Charts workspace (created on first use).
pub fn ensure_charts(app: &App) -> Result<Row> {
    let found = app.global(|con| {
        Ok(con
            .query_row(&format!("SELECT {COLS} FROM workspaces WHERE kind = 'charts'"), [], raw)
            .optional()?)
    })?;
    if let Some(r) = found {
        return Ok(r);
    }
    match create(app, CHARTS_TITLE, None, "charts") {
        Ok(r) => Ok(r),
        // another thread created it first (one Charts: a unique index); this one's directory
        // has no row and goes at the next startup
        Err(_) => app.global(|con| {
            Ok(con.query_row(&format!("SELECT {COLS} FROM workspaces WHERE kind = 'charts'"), [], raw)?)
        }),
    }
}

/// The Charts workspace's id.
pub fn charts_id(app: &App) -> Result<String> {
    Ok(ensure_charts(app)?.id.into_string())
}

/// `con` is on the workspace's file.
pub fn sources_json(con: &Connection) -> Result<Map<String, Value>> {
    let mut st = con.prepare("SELECT name, spec FROM recorded_sources ORDER BY rowid")?;
    let rows: Vec<(String, String)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows
        .into_iter()
        .map(|(n, s)| (n, serde_json::from_str(&s).unwrap_or(Value::Null)))
        .collect())
}

/// Record that the workspace `tx` writes queried source `name` (its spec, to restore on a switch).
pub fn record_source(tx: &Tx<'_>, name: &str, spec: &Value) -> Result<()> {
    tx.execute(
        "INSERT INTO recorded_sources (name, spec) VALUES (?1, ?2) ON CONFLICT (name) DO UPDATE SET spec = excluded.spec",
        params![name, pyjson::dumps(spec)],
    )?;
    Ok(())
}

/// The workspace's settings (`con` is on its file).
pub fn settings(con: &Connection) -> Result<Map<String, Value>> {
    let mut st = con.prepare("SELECT key, value FROM settings ORDER BY key")?;
    let rows: Vec<(String, String)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows
        .into_iter()
        .map(|(k, v)| (k, serde_json::from_str(&v).unwrap_or(Value::Null)))
        .collect())
}

pub fn set_setting(tx: &Tx<'_>, key: &str, value: &Value) -> Result<()> {
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, pyjson::dumps(value)],
    )?;
    Ok(())
}

// bindings ------------------------------------------------------------------------------

/// The workspace `agent` is bound to. An agent seen for the first time (or whose workspace was
/// deleted) is bound to the most recently used open investigation, created when there is none.
pub fn binding(app: &App, agent: &str) -> Result<String> {
    let bound: Option<String> = app.global(|con| {
        Ok(con
            .query_row(
                "SELECT b.workspace FROM bindings b JOIN workspaces w ON w.id = b.workspace \
                 WHERE b.agent = ?1 AND w.state != 'deleting'",
                [agent],
                |r| r.get(0),
            )
            .optional()?)
    })?;
    if let Some(w) = bound {
        return Ok(w);
    }
    let wid = match app.global(most_recent)? {
        Some(w) => w,
        None => {
            let n = app.global(|con| {
                Ok(con.query_row(
                    "SELECT COUNT(*) FROM workspaces WHERE kind = 'investigation'",
                    [],
                    |r| r.get::<_, i64>(0),
                )?)
            })?;
            create(app, &format!("Workspace {}", n + 1), None, "investigation")?
                .id
                .into_string()
        }
    };
    bind(app, agent, &wid)?;
    Ok(wid)
}

/// The workspace `agent` is bound to, if it has a binding (never binds).
pub fn bound_of(app: &App, agent: &str) -> Result<Option<String>> {
    app.global(|con| {
        Ok(con
            .query_row("SELECT workspace FROM bindings WHERE agent = ?1", [agent], |r| r.get(0))
            .optional()?)
    })
}

/// Bind `agent` to `wid` (and mark `wid` used). Its messages in the workspace it leaves that
/// nobody got and no other agent bound there is to get fall back to the pool (design section 9);
/// its context cursor in `wid` starts at the log's head, so it gets what is sent there from now
/// on (and the pool's), not the history. Under the delivery gate: a claim never sees half of it.
pub fn bind(app: &App, agent: &str, wid: &str) -> Result<()> {
    let _gate = app.dispatch.gate();
    let now = app.now_ms();
    let previous = bound_of(app, agent)?;
    let moving = previous.as_deref() != Some(wid);
    if moving && crate::events::receives(agent) {
        // the fallback first: a crash before the binding moves leaves the message both the
        // agent's and the pool's, and whoever takes it first takes both
        if let Some(old) = previous.as_deref()
            && app.state(old).is_ok_and(|s| s != "deleting")
        {
            app.ws_tx_bookkeeping(old, |tx| app.log.fall_back(tx, old, agent))?;
        }
        app.ws_tx_bookkeeping(wid, |tx| {
            let head = app.log.last_seq(tx)?;
            app.log.ack(tx, agent, head)
        })?;
    }
    app.global(|con| {
        con.execute(
            "INSERT INTO bindings (agent, workspace, bound_at_ms) VALUES (?1, ?2, ?3) \
             ON CONFLICT (agent) DO UPDATE SET workspace = excluded.workspace, bound_at_ms = excluded.bound_at_ms",
            params![agent, wid, now],
        )?;
        touch(con, wid, now)
    })?;
    if moving && crate::events::receives(agent) {
        app.presence.changed(agent); // the UI lists who a workspace's messages go to
    }
    Ok(())
}

/// The agents bound to `wid`.
pub fn bound_agents(app: &App, wid: &str) -> Result<Vec<String>> {
    app.global(|con| {
        let mut st = con.prepare("SELECT agent FROM bindings WHERE workspace = ?1 ORDER BY agent")?;
        let out = st.query_map([wid], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(out)
    })
}

/// The agents `wid`'s messages go to: those bound to it that receive deliveries (none: the
/// pool's).
pub fn recipients(app: &App, wid: &str) -> Result<Vec<String>> {
    Ok(bound_agents(app, wid)?
        .into_iter()
        .filter(|a| crate::events::receives(a))
        .collect())
}

// startup recovery ----------------------------------------------------------------------

/// Complete what a crash interrupted, then make sure one investigation exists (Charts is made on first use):
/// - a delete marked `deleting` resumes from its second step;
/// - a directory under `workspaces/` with no registry row, older than [`ORPHAN_AGE_MS`], is
///   removed (a create that crashed after its file).
pub fn recover(app: &App) -> anyhow::Result<()> {
    let deleting: Vec<String> = app
        .global(|con| rows(con, "WHERE state = 'deleting'"))?
        .into_iter()
        .map(|r| r.id.into_string())
        .collect();
    for wid in deleting {
        tracing::info!("resuming the delete of {wid}");
        app.finish_delete(&wid)?;
    }
    let known: HashSet<String> = app
        .global(|con| rows(con, ""))?
        .into_iter()
        .map(|r| r.id.into_string())
        .collect();
    let root = app.settings.data_dir.join("workspaces");
    for entry in std::fs::read_dir(&root)?.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if known.contains(&name) {
            continue;
        }
        let age = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map_or(0, |d| d.as_millis());
        if age >= ORPHAN_AGE_MS {
            tracing::info!("removing {} (no registry row)", entry.path().display());
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    let none = app.global(|con| {
        Ok(con.query_row(
            "SELECT NOT EXISTS (SELECT 1 FROM workspaces WHERE kind = 'investigation')",
            [],
            |r| r.get::<_, bool>(0),
        )?)
    })?;
    if none {
        create(app, "Workspace 1", None, "investigation")?;
    }
    Ok(())
}

// recorded sources ---------------------------------------------------------------------

/// `_state`: `name`'s status against its recorded spec; None when it is free to (re)connect.
fn source_state(app: &App, name: &str, raw: &Value) -> Option<Value> {
    let wanted = match spec::validate(raw) {
        Ok(s) => s,
        Err(issues) => return Some(json!({"name": name, "status": "failed", "error": issues_text(&issues)})),
    };
    let have = app.sources.spec(name);
    let live = app.sources.get(name).is_some();
    if live && have.as_ref() == Some(&wanted) {
        return Some(json!({"name": name, "status": "connected"}));
    }
    if live || have.is_some_and(|h| h != wanted) {
        return Some(json!({
            "name": name,
            "status": "conflict",
            "hint": format!(
                "{} is attached with a different configuration; source_connect the recorded one under another name",
                pyjson::repr_str(name)
            ),
        }));
    }
    None
}

/// `_restore`: reconnect `name` from its recorded spec unless it is live or taken; a dead
/// source answers `failed` and never fails the switch.
async fn restore(app: &Arc<App>, name: &str, raw: &Value) -> Value {
    if let Some(state) = source_state(app, name, raw) {
        return state;
    }
    let wanted = match spec::validate(raw) {
        Ok(s) => s,
        Err(issues) => return json!({"name": name, "status": "failed", "error": issues_text(&issues)}),
    };
    // a recorded spec whose adapter failed to build at startup is known but not live: replace it
    let replace = app.sources.spec(name).is_some();
    match crate::sources::source_connect(app, wanted, replace, "system").await {
        Ok(_) => json!({"name": name, "status": "restored"}),
        Err(e) => {
            tracing::info!("restoring source {name} failed: {e}");
            json!({"name": name, "status": "failed", "error": e.message()})
        }
    }
}

/// `restore_sources`: reconnect the sources `wid` recorded, one restore per name at a time.
pub async fn restore_sources(app: &Arc<App>, wid: &str) -> Result<Vec<Value>> {
    let w = wid.to_string();
    let recorded = app.blocking(move |a| a.ws(&w, sources_json)).await?;
    let mut out = Vec::with_capacity(recorded.len());
    for (name, raw) in &recorded {
        let lock = app.sources.restore_lock(name);
        let _held = lock.lock().await;
        out.push(restore(app, name, raw).await);
    }
    Ok(out)
}

/// `workspace_switch` (R5): bind `agent` to `wid` (this session only; logged as
/// `workspace.bound` in `wid`), then restore the sources it recorded and report each one's state.
pub async fn workspace_switch(app: &Arc<App>, agent: &str, wid: &str, actor: &str) -> Result<Map<String, Value>> {
    let (w, who, ag) = (wid.to_string(), actor.to_string(), agent.to_string());
    let (mut out, restore) = app.blocking(move |a| a.bind_to(&ag, &w, &who)).await?;
    if restore {
        out.insert("sources".into(), Value::Array(restore_sources(app, wid).await?));
    }
    Ok(out)
}

// operations ---------------------------------------------------------------------------

impl App {
    /// `source_states`: the recorded sources' state, without connecting anything (no network).
    fn source_states(&self, wid: &str) -> Result<Vec<Value>> {
        Ok(self
            .ws(wid, sources_json)?
            .iter()
            .map(|(name, raw)| {
                source_state(self, name, raw).unwrap_or_else(|| {
                    json!({
                        "name": name,
                        "status": "disconnected",
                        "hint": "source_connect the recorded spec, or switch away and back to restore it",
                    })
                })
            })
            .collect())
    }

    fn switch_result(&self, wid: &str, previous: Option<&str>) -> Result<Map<String, Value>> {
        let info = self.global(|con| get(self, con, wid))?;
        let threads: Vec<Value> = self
            .ws(wid, |con| self.open_threads(con))?
            .into_iter()
            .take(OPEN_THREADS_SHOWN)
            .collect();
        let sources = self.source_states(wid)?;
        let mut out = Map::new();
        out.insert("workspace".into(), info.to_json());
        out.insert("previous".into(), json!(previous));
        out.insert("counts".into(), info.counts_json());
        out.insert("open_threads".into(), Value::Array(threads));
        out.insert("sources".into(), Value::Array(sources));
        Ok(out)
    }

    /// `workspace_create`: a new investigation, and `agent` (if any: the UI creates for no one)
    /// bound to it.
    pub fn workspace_create(
        &self,
        agent: Option<&str>,
        title: &str,
        question: Option<&str>,
        actor: &str,
    ) -> Result<Map<String, Value>> {
        // the UI creates and promotes for no agent: nothing was bound before
        let previous = agent.map(|a| binding(self, a)).transpose()?;
        let r = create(self, title, question, "investigation")?;
        self.ws_tx(&r.id, |tx| {
            self.log.append(
                tx,
                actor,
                "workspace.created",
                Some(&r.id),
                json!({"title": r.title, "question": r.question}),
            )?;
            Ok(())
        })?;
        if let Some(a) = agent {
            bind(self, a, &r.id)?;
        }
        // a new workspace has recorded no sources: there is nothing to restore
        let mut out = self.switch_result(&r.id, previous.as_deref())?;
        out.insert("created".into(), json!(true));
        Ok(out)
    }

    /// The store half of [`workspace_switch`]: bind `agent` to `wid` and answer with its
    /// recorded sources' states. `.1`: whether the caller is to restore them (false for a
    /// switch to the workspace already bound, which reports the sources as they are).
    fn bind_to(&self, agent: &str, wid: &str, actor: &str) -> Result<(Map<String, Value>, bool)> {
        let previous = binding(self, agent)?;
        let r = self.global(|con| row(con, wid))?;
        if r.kind == "charts" {
            return Err(AppError::invalid(format!(
                "{wid} is the Charts page, not an investigation: plot(target=\"charts\") draws there \
                 without a switch, and workspace_promote moves a chart into an investigation"
            )));
        }
        if r.state == "closed" {
            return Err(AppError::invalid(format!(
                "{wid} is closed: workspace_reopen it first (a closed workspace is read-only)"
            )));
        }
        if wid == previous {
            return Ok((self.switch_result(wid, Some(&previous))?, false));
        }
        self.ws_tx(wid, |tx| {
            self.log.append(
                tx,
                actor,
                "workspace.bound",
                Some(wid),
                json!({"agent": agent, "from": previous}),
            )?;
            Ok(())
        })?;
        bind(self, agent, wid)?;
        Ok((self.switch_result(wid, Some(&previous))?, true))
    }

    /// `workspace_update`: title and question (closing is [`App::workspace_close`]).
    pub fn workspace_update(
        &self,
        wid: &str,
        title: Option<&str>,
        question: Option<&str>,
        actor: &str,
    ) -> Result<WorkspaceInfo> {
        let before = self.global(|con| row(con, wid))?;
        let title = title.map(valid_title).transpose()?;
        let question = question.map(|q| valid_question(Some(q))).transpose()?;
        self.ws_tx(wid, |tx| {
            let mut changed = Map::new();
            if let Some(t) = title.filter(|t| *t != before.title) {
                tx.execute("UPDATE workspaces SET title = ?1 WHERE id = ?2", params![t, wid])?;
                changed.insert("title".into(), json!(t));
            }
            if let Some(q) = question.filter(|q| *q != before.question) {
                tx.execute("UPDATE workspaces SET question = ?1 WHERE id = ?2", params![q, wid])?;
                changed.insert("question".into(), json!(q));
            }
            if !changed.is_empty() {
                self.log
                    .append(tx, actor, "workspace.updated", Some(wid), Value::Object(changed))?;
            }
            Ok(())
        })?;
        self.global(|con| get(self, con, wid))
    }

    /// R7 `workspace_close`: read-only from now on, hidden from the default list, its kernel
    /// stopped and its connections dropped. Bindings to it stay (their writes are refused).
    pub fn workspace_close(&self, wid: &str, actor: &str) -> Result<WorkspaceInfo> {
        let r = self.global(|con| row(con, wid))?;
        if r.kind == "charts" {
            return Err(AppError::invalid(
                "the Charts workspace is persistent and cannot be closed",
            ));
        }
        if r.state == "open" {
            self.ws_tx_bookkeeping(wid, |tx| {
                tx.execute(
                    "UPDATE workspaces SET state = 'closed' WHERE id = ?1 AND state = 'open'",
                    [wid],
                )?;
                self.log.append(tx, actor, "workspace.closed", Some(wid), json!({}))?;
                Ok(())
            })?;
            self.compute.kernels.shutdown(wid);
            self.drop_connections(wid);
        }
        self.global(|con| get(self, con, wid))
    }

    /// R7 `workspace_reopen`: writable again. Viewing never reopens; only this does.
    pub fn workspace_reopen(&self, wid: &str, actor: &str) -> Result<WorkspaceInfo> {
        let r = self.global(|con| row(con, wid))?;
        if r.state == "closed" {
            self.ws_tx_bookkeeping(wid, |tx| {
                tx.execute(
                    "UPDATE workspaces SET state = 'open' WHERE id = ?1 AND state = 'closed'",
                    [wid],
                )?;
                self.log.append(tx, actor, "workspace.reopened", Some(wid), json!({}))?;
                touch(tx, wid, self.now_ms())
            })?;
        }
        self.global(|con| get(self, con, wid))
    }

    /// `workspace_list`: `(the caller's binding, rows, how many more)`.
    pub fn workspace_list(
        &self,
        bound: Option<&str>,
        include_closed: bool,
        limit: Option<usize>,
    ) -> Result<(Option<String>, Vec<WorkspaceInfo>, usize)> {
        let rows = self.global(|con| list(self, con, include_closed))?;
        let n = rows.len();
        let shown: Vec<WorkspaceInfo> = match limit {
            Some(l) => rows.into_iter().take(l).collect(),
            None => rows,
        };
        let more = n - shown.len();
        Ok((bound.map(String::from), shown, more))
    }

    /// `workspace_promote`: copy Charts panel `panel_id` into investigation `into` (None: a new
    /// one, titled by the panel's question), and bind `agent` there when given. Idempotent: the
    /// copy's `promoted_from` is unique per workspace, so a retry finds the copy (and, with no
    /// `into`, the investigation it made) instead of copying twice. `.1`: the copy's id.
    pub fn workspace_promote(
        &self,
        agent: Option<&str>,
        panel_id: &str,
        into: Option<&str>,
        actor: &str,
    ) -> Result<(Map<String, Value>, String)> {
        let charts = charts_id(self)?;
        let panel = self
            .ws(&charts, |con| panels::get(con, panel_id))
            .map_err(|e| match e {
                AppError::NotFound(_) => AppError::invalid(format!(
                    "{panel_id} is not on the Charts page; only a charts panel is promoted"
                )),
                e => e,
            })?;
        // the UI creates and promotes for no agent: nothing was bound before
        let previous = agent.map(|a| binding(self, a)).transpose()?;
        let target = match into {
            Some(w) => {
                let r = self.global(|con| row(con, w))?;
                if r.kind != "investigation" {
                    return Err(AppError::invalid(format!(
                        "{w} is the Charts page; promote into an investigation"
                    )));
                }
                w.to_string()
            }
            None => match self.promoted_copy(panel_id)? {
                Some((w, _)) => w,
                None => create(
                    self,
                    &cut(&panel.question, TITLE_MAX),
                    Some(&cut(&panel.question, QUESTION_MAX)),
                    "investigation",
                )?
                .id
                .into_string(),
            },
        };
        let copy = self.ws_tx(&target, |tx| {
            let found: Option<String> = tx
                .query_row("SELECT id FROM panels WHERE promoted_from = ?1", [panel_id], |r| {
                    r.get(0)
                })
                .optional()?;
            if let Some(id) = found {
                return Ok(id);
            }
            let copy = panels::create(self, tx, &panel.question, &panel.spec, &panel.datasets)?;
            tx.execute(
                "UPDATE panels SET promoted_from = ?1 WHERE id = ?2",
                params![panel_id, copy.id.as_str()],
            )?;
            self.log.append(
                tx,
                actor,
                "panel.created",
                Some(&copy.id),
                json!({"question": copy.question, "promoted_from": panel_id}),
            )?;
            Ok(copy.id.into_string())
        })?;
        self.ws_tx(&charts, |tx| {
            self.log.append(
                tx,
                actor,
                "panel.promoted",
                Some(panel_id),
                json!({"workspace_id": target, "panel": copy}),
            )?;
            Ok(())
        })?;
        if let Some(a) = agent {
            bind(self, a, &target)?;
        }
        let mut out = self.switch_result(&target, previous.as_deref())?;
        if previous.as_deref() != Some(target.as_str()) {
            out.insert("created".into(), json!(into.is_none()));
        }
        Ok((out, copy))
    }

    /// The open investigation holding a copy of Charts panel `panel_id`, and the copy's id.
    fn promoted_copy(&self, panel_id: &str) -> Result<Option<(String, String)>> {
        for r in self.global(all)? {
            if r.kind != "investigation" || r.state != "open" {
                continue;
            }
            let found: Option<String> = self.ws(&r.id, |con| {
                Ok(con
                    .query_row("SELECT id FROM panels WHERE promoted_from = ?1", [panel_id], |x| {
                        x.get(0)
                    })
                    .optional()?)
            })?;
            if let Some(p) = found {
                return Ok(Some((r.id.into_string(), p)));
            }
        }
        Ok(None)
    }

    /// `workspace_delete`: only a closed workspace, and only with `confirm` = its id (the refusal
    /// names what cites it). Then [`App::finish_delete`].
    pub fn workspace_delete(&self, wid: &str, confirm: Option<&str>, actor: &str) -> Result<Value> {
        let r = self.global(|con| row(con, wid))?;
        if r.kind == "charts" {
            return Err(AppError::invalid(
                "the Charts workspace is persistent and cannot be deleted",
            ));
        }
        if r.state != "closed" {
            return Err(AppError::invalid(format!(
                "{wid} is not closed: close it first (workspace_close); only a closed workspace can be deleted"
            )));
        }
        let cited_by = self.cited_by(wid)?;
        if confirm != Some(wid) {
            return Err(AppError::invalid(format!(
                "deleting {wid} {} is irreversible{}: pass confirm={} to go ahead",
                pyjson::repr_str(&r.title),
                if cited_by.is_empty() {
                    String::new()
                } else {
                    format!("; {}", citations(&cited_by))
                },
                pyjson::repr_str(wid)
            )));
        }
        // what it holds, for the answer (read before the file goes)
        let (counts, owned, used) = self.ws(wid, |con| {
            let n = |sql: &str| -> Result<i64> { Ok(con.query_row(sql, [], |x| x.get(0))?) };
            let counts = (
                n("SELECT COUNT(*) FROM panels")?,
                n("SELECT COUNT(*) FROM objects")?,
                n("SELECT COUNT(*) FROM main.events")?,
                n("SELECT COUNT(*) FROM objects WHERE kind = 'code'")?,
            );
            let mut st = con.prepare("SELECT id FROM panels UNION ALL SELECT id FROM objects")?;
            let owned: Vec<String> = st.query_map([], |x| x.get(0))?.collect::<rusqlite::Result<_>>()?;
            Ok((counts, owned, crate::refs::referenced(con)?))
        })?;
        // step 1: refused everywhere from now on; the catalog's pointers to its objects go with it
        let pointers = self.global_tx(|tx| {
            let n = tx.execute(
                "UPDATE workspaces SET state = 'deleting' WHERE id = ?1 AND state = 'closed'",
                [wid],
            )?;
            if n == 0 {
                return Err(AppError::invalid(format!(
                    "{wid} was reopened while it was being deleted; kept"
                )));
            }
            let ids = pyjson::dumps(&json!(owned));
            let a = tx.execute(
                "DELETE FROM catalog_findings WHERE finding_id IN (SELECT value FROM json_each(?1))",
                [&ids],
            )?;
            let b = tx.execute(
                "DELETE FROM catalog_binding_gaps WHERE gap_id IN (SELECT value FROM json_each(?1))",
                [&ids],
            )?;
            Ok((a + b) as i64)
        })?;
        let collected = self.finish_delete(wid)?;
        let kept: Vec<&String> = used.iter().filter(|d| !collected.contains(d)).collect();
        let removed = json!({
            "panels": counts.0, "objects": counts.1, "events": counts.2,
            "datasets": collected.len(), "run_dirs": counts.3, "catalog_pointers": pointers,
        });
        self.global_tx(|tx| {
            self.log.append(
                tx,
                actor,
                "workspace.deleted",
                Some(wid),
                json!({"title": r.title, "removed": removed}),
            )?;
            Ok(())
        })?;
        Ok(json!({
            "deleted": wid,
            "title": r.title,
            "removed": removed,
            "datasets_kept": kept,
            "cited_by": cited_by.iter().take(CITED_SHOWN).collect::<Vec<_>>(),
            "cited_by_total": cited_by.len(),
        }))
    }

    /// Steps 2 to 5 of a delete (the row is `deleting`): stop the kernel, remove the directory
    /// (and with it the delivery cursors), collect the datasets nothing references now, delete
    /// the row and the bindings to it. Startup resumes here after a crash. The collected ids.
    pub fn finish_delete(&self, wid: &str) -> Result<Vec<String>> {
        self.compute.kernels.shutdown(wid);
        self.drop_connections(wid);
        let dir = self.workspace_dir(wid);
        if dir.exists() {
            std::fs::remove_dir_all(&dir)
                .map_err(|e| AppError::Internal(format!("cannot remove {}: {e}", dir.display())))?;
        }
        // before the row goes: a crash until then resumes here at startup (the GC skips a
        // workspace being deleted)
        let collected = crate::datasets::gc(self)?;
        self.global(|con| {
            con.execute("DELETE FROM bindings WHERE workspace = ?1", [wid])?;
            con.execute("DELETE FROM workspaces WHERE id = ?1 AND state = 'deleting'", [wid])?;
            Ok(())
        })?;
        Ok(collected)
    }

    /// What outside `wid` cites its objects: other workspaces' explicit citations
    /// (`external_refs`), and lessons and proposals it produced.
    fn cited_by(&self, wid: &str) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for r in self.global(all)? {
            if r.id == wid {
                continue;
            }
            let refs: Vec<(String, String)> = self.ws(&r.id, |con| {
                let mut st = con.prepare("SELECT by, id FROM external_refs WHERE workspace = ?1 ORDER BY by, id")?;
                let out = st
                    .query_map([wid], |x| Ok((x.get(0)?, x.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(out)
            })?;
            let mut by: Vec<(String, Vec<String>)> = Vec::new();
            for (b, id) in refs {
                match by.last_mut() {
                    Some((last, ids)) if *last == b => ids.push(id),
                    _ => by.push((b, vec![id])),
                }
            }
            for (b, ids) in by {
                out.push(format!("{b} in {} cites {}", r.id, ids.join(", ")));
            }
        }
        self.global(|con| {
            for (table, what) in [("lessons", "lesson"), ("catalog_proposals", "catalog proposal")] {
                let mut st = con.prepare(&format!("SELECT id FROM {table} WHERE workspace = ?1 ORDER BY id"))?;
                let ids: Vec<String> = st.query_map([wid], |x| x.get(0))?.collect::<rusqlite::Result<_>>()?;
                for id in ids {
                    out.push(format!("{what} {id} in the retrospective came from {wid}"));
                }
            }
            Ok(())
        })?;
        Ok(out)
    }

    // panels ------------------------------------------------------------------------------

    pub fn close_panel(&self, wid: &str, panel_id: &str, actor: &str) -> Result<Panel> {
        self.ws_tx(wid, |tx| close_panel_in(self, tx, panel_id, actor, json!({})))
    }

    pub fn reopen_panel(&self, wid: &str, panel_id: &str, actor: &str) -> Result<Panel> {
        self.ws_tx(wid, |tx| {
            let p = panels::get(tx, panel_id)?;
            if !p.closed {
                return Ok(p);
            }
            let p = panels::set_closed(tx, panel_id, false)?;
            self.log.append(tx, actor, "panel.reopened", Some(&p.id), json!({}))?;
            Ok(p)
        })
    }

    /// Close every open group, then every open panel of `wid`.
    pub fn close_all(&self, wid: &str, actor: &str) -> Result<Value> {
        self.ws_tx(wid, |tx| {
            let groups: Vec<Value> = objects::list(tx, "panel_group", true)?
                .into_iter()
                .filter(|g| !pyjson::truthy(g.get("closed")))
                .collect();
            let before = panels::list(tx, false)?.len();
            for g in &groups {
                let gid = g["id"].as_str().unwrap_or_default().to_string();
                for role in g.get("roles").and_then(Value::as_array).cloned().unwrap_or_default() {
                    if let Some(pid) = role.get("panel").and_then(Value::as_str)
                        && !panels::get(tx, pid)?.closed
                    {
                        close_panel_in(self, tx, pid, actor, json!({"group": gid}))?;
                    }
                }
                let mut g2 = g.clone();
                g2["closed"] = json!(true);
                objects::update(tx, &gid, &g2)?;
                self.log
                    .append(tx, actor, "panel_group.closed", Some(&gid), json!({}))?;
            }
            for p in panels::list(tx, false)? {
                close_panel_in(self, tx, &p.id, actor, json!({}))?;
            }
            Ok(json!({"panels_closed": before, "groups_closed": groups.len()}))
        })
    }

    // reads -------------------------------------------------------------------------------

    /// `con` is on the workspace's file.
    pub fn open_threads(&self, con: &Connection) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        for tid in open_thread_ids(con)? {
            let t = objects::thread(con, &tid)?;
            let last = t
                .get("messages")
                .and_then(Value::as_array)
                .and_then(|m| m.last())
                .and_then(|m| m.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("");
            out.push(
                json!({"id": tid, "anchor": t.get("anchor").cloned().unwrap_or(Value::Null), "last": cut(last, 200)}),
            );
        }
        Ok(out)
    }

    /// `workspace_get`: compact state for Claude, newest first, cut to BRIEF_BUDGET_BYTES.
    pub fn brief(&self, wid: &str) -> Result<Value> {
        let info = self.global(|con| get(self, con, wid))?;
        self.ws(wid, |con| {
            let all_findings = objects::list(con, "finding", true)?;
            let cited: HashSet<String> = all_findings
                .iter()
                .flat_map(|f| {
                    f.get("hypotheses")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                })
                .filter_map(|l| l.get("id").and_then(Value::as_str).map(String::from))
                .collect();
            let mut all_hyps = objects::hypotheses(con)?;
            all_hyps.reverse();
            let hidden = |h: &Value| pyjson::truthy(h.get("hidden"));
            let hid = |h: &Value| h["id"].as_str().unwrap_or_default().to_string();
            let hidden_count = all_hyps
                .iter()
                .filter(|h| hidden(h) && !cited.contains(&hid(h)))
                .count();
            let hyps: Vec<Value> = all_hyps
                .iter()
                .filter(|h| !hidden(h) || cited.contains(&hid(h)))
                .map(|h| {
                    let mut o = json!({"id": h["id"], "status": h["status"], "statement": h["statement"]});
                    if hidden(h) {
                        o["hidden"] = json!(true);
                    }
                    o
                })
                .collect();
            let finds: Vec<Value> = all_findings
                .iter()
                .rev()
                .map(|f| {
                    let mut o = json!({"id": f["id"], "claim": f["claim"], "verdict": f["verdict"]});
                    if let Some(flags) = f
                        .get("evidence_flags")
                        .and_then(Value::as_array)
                        .filter(|a| !a.is_empty())
                    {
                        let set: BTreeSet<String> = flags
                            .iter()
                            .filter_map(|e| e.get("flag").and_then(Value::as_str).map(String::from))
                            .collect();
                        o["uncertainty"] = json!(set);
                    }
                    let sources = crate::findings::sources(f);
                    if !sources.is_empty() {
                        o["sources"] = json!(sources);
                    }
                    if let Some(st) = f
                        .get("scope_check")
                        .and_then(|s| s.get("status"))
                        .and_then(Value::as_str)
                        && st != "covered"
                    {
                        o["scope"] = json!(st);
                    }
                    o
                })
                .collect();
            let open_threads = self.open_threads(con)?;
            let panel_rows: Vec<Value> = panels::list(con, false)?
                .iter()
                .map(|p| {
                    let mut o = json!({"id": p.id, "question": p.question, "status": p.status});
                    if let Some(sel) = p
                        .spec
                        .get("y")
                        .and_then(|y| y.get("selected"))
                        .filter(|s| pyjson::truthy(Some(s)))
                    {
                        o["y_view"] = sel.get("label").cloned().unwrap_or(Value::Null);
                    }
                    if let Some(sv) = p.spec.get("signal").filter(|s| pyjson::truthy(Some(s)))
                        && pyjson::truthy(sv.get("selected"))
                    {
                        o["data_view"] = sv["selected"].clone();
                    }
                    if let Some(gr) = p.spec.get("group").filter(|g| pyjson::truthy(Some(g))) {
                        o["group"] = json!(format!(
                            "{}:{}",
                            pyjson::py_str(gr.get("id").unwrap_or(&Value::Null)),
                            pyjson::py_str(gr.get("role").unwrap_or(&Value::Null))
                        ));
                    }
                    if let Some(mg) = p.spec.get("marginal").filter(|m| pyjson::truthy(Some(m)))
                        && let Some(key) = mg.get("reference").and_then(Value::as_str)
                        && let Some(r) = p
                            .spec
                            .get("references")
                            .and_then(|r| r.get(key))
                            .filter(|r| pyjson::truthy(Some(r)))
                    {
                        o["marginal"] = r.get("label").cloned().unwrap_or(Value::Null);
                    }
                    o
                })
                .collect();
            let closed: Vec<Value> = panels::list(con, true)?
                .iter()
                .filter(|p| p.closed)
                .map(|p| json!({"id": p.id, "question": p.question}))
                .collect();
            let groups: Vec<Value> = objects::list(con, "panel_group", true)?
                .iter()
                .rev()
                .map(|g| {
                    let mut o = json!({"id": g["id"], "kind": g["kind"], "key": g["key"], "panels": group_panels(g)});
                    if pyjson::truthy(g.get("closed")) {
                        o["closed"] = json!(true);
                    }
                    o
                })
                .collect();
            let code: Vec<Value> = objects::list(con, "code", true)?
                .iter()
                .rev()
                .map(|c| {
                    let outs: Vec<Value> = c
                        .get("outputs")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .map(|o| o.get("dataset").cloned().unwrap_or(Value::Null))
                                .collect()
                        })
                        .unwrap_or_default();
                    json!({"id": c["id"], "status": c["status"], "outputs": outs})
                })
                .collect();
            let mut out = Map::new();
            let mut head = json!({"id": info.id, "title": info.title, "question": info.question, "kind": info.kind});
            if info.closed {
                head["closed"] = json!(true);
            }
            out.insert("workspace".into(), head);
            out.insert("panels".into(), Value::Array(panel_rows));
            out.insert("closed_panels".into(), Value::Array(closed));
            out.insert("groups".into(), Value::Array(groups));
            out.insert("hypotheses".into(), Value::Array(hyps));
            if hidden_count > 0 {
                out.insert("hypotheses_hidden".into(), json!(hidden_count));
            }
            out.insert("findings".into(), Value::Array(finds));
            out.insert("open_threads".into(), Value::Array(open_threads));
            out.insert("code".into(), Value::Array(code));
            out.insert("last_seq".into(), json!(self.log.last_seq(con)?));
            let keys = [
                "closed_panels",
                "groups",
                "panels",
                "hypotheses",
                "findings",
                "open_threads",
                "code",
            ];
            let mut cuts: Vec<(&str, usize)> = keys.iter().map(|k| (*k, 0)).collect();
            let size = |out: &Map<String, Value>, cuts: &[(&str, usize)]| {
                let mut v = out.clone();
                for (k, n) in cuts {
                    if *n > 0 {
                        v.insert(format!("more_{k}"), json!(n));
                    }
                }
                pyjson::dumps(&Value::Object(v)).len()
            };
            while size(&out, &cuts) > BRIEF_BUDGET_BYTES {
                // max() keeps the first key of the longest list
                let len = |k: &str| out.get(k).and_then(Value::as_array).map_or(0, Vec::len);
                let mut best = 0;
                for i in 1..cuts.len() {
                    if len(cuts[i].0) > len(cuts[best].0) {
                        best = i;
                    }
                }
                let key = cuts[best].0;
                if len(key) == 0 {
                    break;
                }
                if let Some(Value::Array(a)) = out.get_mut(key) {
                    a.pop();
                }
                cuts[best].1 += 1;
            }
            for (k, n) in cuts {
                if n > 0 {
                    out.insert(format!("more_{k}"), json!(n));
                }
            }
            Ok(Value::Object(out))
        })
    }

    /// `workspace_activity`: workspace `wid`'s log (seq is per workspace).
    pub fn activity(&self, wid: &str, since: Option<i64>, limit: i64) -> Result<Value> {
        self.ws(wid, |con| {
            let (start, events) = match since {
                None => {
                    let ev = self.log.tail(con, wid, limit)?;
                    let start = match ev.first() {
                        Some(e) => e.seq - 1,
                        None => self.log.last_seq(con)?,
                    };
                    (start, ev)
                }
                Some(s) => (s, self.log.since(con, wid, s.max(0), limit)?),
            };
            let rows: Vec<Value> = events
                .iter()
                .map(|e| {
                    json!({"seq": e.seq, "actor": e.actor, "type": e.kind, "object_id": e.object_id,
                           "summary": describe_event(e)})
                })
                .collect();
            let last = self.log.last_seq(con)?;
            let next = events.last().map_or(start, |e| e.seq);
            Ok(json!({"events": rows, "last_seq": last, "next_since": next, "truncated": next < last}))
        })
    }

    /// `GET /api/w/{wid}/snapshot` (design section 8): workspace `wid`'s state for the UI. `seq`
    /// is its own log's last seq, read in the same read transaction as the rows; every object
    /// carries `workspace_id`.
    pub fn snapshot(&self, wid: &str) -> Result<Value> {
        let info = self.global(|con| get(self, con, wid))?;
        self.ws(wid, |con| {
            // one read transaction: the rows and `seq` are of the same moment
            con.execute_batch("BEGIN DEFERRED")?;
            let out = self.snapshot_rows(con, &info);
            let _ = con.execute_batch(if out.is_ok() { "COMMIT" } else { "ROLLBACK" });
            let mut out = out?;
            stamp_objects(&mut out, wid);
            Ok(out)
        })
    }

    fn snapshot_rows(&self, con: &Connection, info: &WorkspaceInfo) -> Result<Value> {
        {
            let open: Vec<Value> = panels::list(con, false)?.iter().map(Panel::to_json).collect();
            let closed: Vec<Value> = panels::list(con, true)?
                .iter()
                .filter(|p| p.closed)
                .map(Panel::to_json)
                .collect();
            let groups = objects::list(con, "panel_group", true)?;
            let closed_groups: Vec<Value> = groups
                .iter()
                .filter(|g| pyjson::truthy(g.get("closed")))
                .map(|g| json!({"id": g["id"], "kind": g["kind"], "key": g["key"], "panels": group_panels(g)}))
                .collect();
            let code: Vec<Value> = objects::list(con, "code", true)?.iter().map(code_brief).collect();
            let seqs: HashMap<String, i64> = self.log.message_seqs(con)?.into_iter().collect();
            let mut threads = objects::threads(con)?;
            for t in &mut threads {
                if let Some(Value::Array(ms)) = t.get_mut("messages") {
                    for m in ms {
                        let id = m.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                        m["seq"] = seqs.get(&id).map_or(Value::Null, |s| json!(s));
                    }
                }
            }
            Ok(json!({
                "panels": open,
                "annotations": objects::list(con, "annotation", false)?,
                "hypotheses": objects::hypotheses(con)?,
                "findings": objects::list(con, "finding", true)?
                    .into_iter()
                    .map(|f| crate::findings::resolve_citations(self, f))
                    .collect::<Vec<_>>(),
                "gaps": objects::list(con, "gap", true)?,
                "groups": groups.iter().filter(|g| !pyjson::truthy(g.get("closed"))).collect::<Vec<_>>(),
                "closed_panels": closed,
                "closed_groups": closed_groups,
                "code": code,
                "threads": threads,
                "seq": self.log.last_seq(con)?,
                "workspace_id": info.id,
                "workspace": {
                    "id": info.id, "title": info.title, "question": info.question, "closed": info.closed,
                    "kind": info.kind, "created_at_ms": info.created_at_ms,
                },
            }))
        }
    }
}

/// R6 in the snapshot: every object of its lists names its workspace.
fn stamp_objects(snapshot: &mut Value, wid: &str) {
    let Some(o) = snapshot.as_object_mut() else { return };
    for (k, v) in o.iter_mut() {
        if k == "workspace" {
            continue;
        }
        if let Value::Array(items) = v {
            for item in items {
                if let Some(m) = item.as_object_mut() {
                    m.entry("workspace_id").or_insert_with(|| json!(wid));
                }
            }
        }
    }
}

fn close_panel_in(app: &App, tx: &Tx<'_>, panel_id: &str, actor: &str, payload: Value) -> Result<Panel> {
    let p = panels::set_closed(tx, panel_id, true)?;
    app.log.append(tx, actor, "panel.closed", Some(&p.id), payload)?;
    Ok(p)
}

fn group_panels(g: &Value) -> Vec<Value> {
    g.get("roles")
        .and_then(Value::as_array)
        .map(|rs| {
            rs.iter()
                .filter_map(|r| r.get("panel").filter(|p| pyjson::truthy(Some(p))).cloned())
                .collect()
        })
        .unwrap_or_default()
}

/// A code node without its code text and output streams.
pub fn code_brief(c: &Value) -> Value {
    let g = |k: &str| c.get(k).cloned().unwrap_or(Value::Null);
    let outs: Vec<Value> = c
        .get("outputs")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|o| o.get("dataset").cloned().unwrap_or(Value::Null))
                .collect()
        })
        .unwrap_or_default();
    json!({
        "id": g("id"), "status": g("status"), "exec_status": g("exec_status"), "inputs": g("inputs"),
        "outputs": outs, "author": g("author"), "created_at_ms": g("created_at_ms"),
        "finished_at_ms": g("finished_at_ms"), "duration_s": g("duration_s"), "rerun_of": g("rerun_of"),
        "error": g("error"), "restarted": g("restarted"),
    })
}

/// The confirm prompt's list of citers.
fn citations(cited_by: &[String]) -> String {
    let shown = cited_by
        .iter()
        .take(CITED_SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join("; ");
    let more = cited_by.len() as i64 - CITED_SHOWN as i64;
    format!(
        "objects outside it cite its objects and will point at nothing ({shown}{})",
        if more > 0 {
            format!("; and {more} more")
        } else {
            String::new()
        }
    )
}
