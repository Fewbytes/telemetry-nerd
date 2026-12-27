//! Workspaces: the registry (`workspace/registry.py`), create/switch/update/delete
//! (`core/workspaces.py`), the reference sweep (`workspace/sweep.py`), and the reads Claude and
//! the UI get (brief, activity, snapshot; `core/workspace_service.py`).
//!
//! The Python daemon pins "the current workspace" in a ContextVar; here every call names the
//! workspace it acts on, and only switch/create change `App::active`.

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
pub const BRIEF_BUDGET_BYTES: usize = 4096;
pub const CITED_SHOWN: usize = 10;
pub const DEFAULT_HIGHLIGHT_TTL_MS: i64 = 300_000;

const COLS: &str = "id, title, question, created_at_ms, opened_at_ms, archived, kind";

const OPEN_THREADS: &str = "SELECT t.id FROM objects t WHERE t.workspace = ?1 AND t.kind = 'thread' AND t.deleted = 0 \
     AND (SELECT json_extract(m.data, '$.author') FROM objects m \
     WHERE m.kind = 'message' AND m.anchor = t.id \
     ORDER BY m.created_at_ms DESC, CAST(substr(m.id, 2) AS INTEGER) DESC, m.rowid DESC \
     LIMIT 1) = 'user' \
     ORDER BY t.created_at_ms DESC, CAST(substr(t.id, 2) AS INTEGER) DESC, t.rowid DESC";

pub fn open_thread_ids(con: &Connection, wid: &str) -> Result<Vec<String>> {
    let mut st = con.prepare(OPEN_THREADS)?;
    let out = st.query_map([wid], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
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

/// Python `str.strip()` (Unicode whitespace).
fn strip(s: &str) -> &str {
    s.trim()
}

fn valid_title(title: &str) -> Result<String> {
    let t = strip(title);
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
    let q = strip(q.unwrap_or(""));
    if chars(q) > QUESTION_MAX {
        return Err(AppError::invalid(format!(
            "workspace question is {} characters; the limit is {QUESTION_MAX}",
            chars(q)
        )));
    }
    Ok(if q.is_empty() { None } else { Some(q.to_string()) })
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceInfo {
    pub id: String,
    pub title: String,
    pub question: Option<String>,
    pub created_at_ms: i64,
    pub opened_at_ms: i64,
    pub archived: bool,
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
            "opened_at_ms": self.opened_at_ms,
            "archived": self.archived,
            "last_activity_ms": self.last_activity_ms,
            "kind": self.kind,
            "counts": self.counts_json(),
        })
    }
}

fn info(con: &Connection, r: (String, String, Option<String>, i64, i64, i64, String)) -> Result<WorkspaceInfo> {
    let wid = r.0;
    let one = |sql: &str, args: &[&dyn rusqlite::ToSql]| -> Result<i64> { Ok(con.query_row(sql, args, |x| x.get(0))?) };
    let panels = one(
        "SELECT COUNT(*) FROM panels WHERE workspace = ?1 AND closed = 0",
        &[&wid],
    )?;
    let hyps = one(
        "SELECT COUNT(*) FROM objects WHERE workspace = ?1 AND kind = 'hypothesis' AND deleted = 0",
        &[&wid],
    )?;
    let finds = one(
        "SELECT COUNT(*) FROM objects WHERE workspace = ?1 AND kind = 'finding' AND deleted = 0",
        &[&wid],
    )?;
    let threads = open_thread_ids(con, &wid)?.len() as i64;
    let last: Option<i64> = con.query_row("SELECT MAX(ts_ms) FROM events WHERE workspace = ?1", [&wid], |x| {
        x.get(0)
    })?;
    Ok(WorkspaceInfo {
        id: wid,
        title: r.1,
        question: r.2,
        created_at_ms: r.3,
        opened_at_ms: r.4,
        archived: r.5 != 0,
        kind: r.6,
        last_activity_ms: last.unwrap_or(0),
        counts: vec![
            ("panels", panels),
            ("hypotheses", hyps),
            ("findings", finds),
            ("open_threads", threads),
        ],
    })
}

type Row = (String, String, Option<String>, i64, i64, i64, String);

fn raw(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
    ))
}

pub fn get(con: &Connection, wid: &str) -> Result<WorkspaceInfo> {
    let r = con
        .query_row(&format!("SELECT {COLS} FROM workspaces WHERE id = ?1"), [wid], raw)
        .optional()?
        .ok_or_else(|| AppError::not_found(format!("workspace {wid} not found")))?;
    info(con, r)
}

pub fn list(con: &Connection, include_archived: bool) -> Result<Vec<WorkspaceInfo>> {
    let wh = if include_archived { "" } else { " WHERE archived = 0" };
    let mut st = con.prepare(&format!("SELECT {COLS} FROM workspaces{wh}"))?;
    let rows: Vec<Row> = st.query_map([], raw)?.collect::<rusqlite::Result<_>>()?;
    let mut infos = rows.into_iter().map(|r| info(con, r)).collect::<Result<Vec<_>>>()?;
    // stable, newest first: ties keep table order, as Python's sort(reverse=True)
    infos.sort_by(|a, b| {
        let ka = a.last_activity_ms.max(a.opened_at_ms);
        let kb = b.last_activity_ms.max(b.opened_at_ms);
        kb.cmp(&ka)
    });
    Ok(infos)
}

pub fn create_row(con: &Connection, title: &str, question: Option<&str>, now: i64) -> Result<WorkspaceInfo> {
    let (title, question) = (valid_title(title)?, valid_question(question)?);
    let wid = tn_store::workspace_db::next_id(con, "w")?;
    con.execute(
        "INSERT INTO workspaces (id, title, question, created_at_ms, opened_at_ms) VALUES (?1, ?2, ?3, ?4, ?4)",
        params![wid, title, question, now],
    )?;
    get(con, &wid)
}

/// The one persistent Charts workspace, created (unopened) on first use.
pub fn ensure_charts(con: &Connection, now: i64) -> Result<WorkspaceInfo> {
    let id: Option<String> = con
        .query_row("SELECT id FROM workspaces WHERE kind = 'charts'", [], |r| r.get(0))
        .optional()?;
    if let Some(id) = id {
        return get(con, &id);
    }
    let wid = tn_store::workspace_db::next_id(con, "w")?;
    con.execute(
        "INSERT INTO workspaces (id, title, created_at_ms, opened_at_ms, kind) VALUES (?1, ?2, ?3, 0, 'charts')",
        params![wid, CHARTS_TITLE, now],
    )?;
    get(con, &wid)
}

fn update_row(
    con: &Connection,
    wid: &str,
    title: Option<&str>,
    question: Option<&str>,
    archived: Option<bool>,
) -> Result<WorkspaceInfo> {
    get(con, wid)?;
    let title = title.map(valid_title).transpose()?;
    let question = question.map(|q| valid_question(Some(q))).transpose()?;
    if let Some(t) = title {
        con.execute("UPDATE workspaces SET title = ?1 WHERE id = ?2", params![t, wid])?;
    }
    if let Some(q) = question {
        con.execute("UPDATE workspaces SET question = ?1 WHERE id = ?2", params![q, wid])?;
    }
    if let Some(a) = archived {
        con.execute(
            "UPDATE workspaces SET archived = ?1 WHERE id = ?2",
            params![a as i64, wid],
        )?;
    }
    get(con, wid)
}

fn mark_opened(con: &Connection, wid: &str, now: i64) -> Result<()> {
    get(con, wid)?;
    let top: i64 = con.query_row("SELECT MAX(opened_at_ms) FROM workspaces", [], |r| r.get(0))?;
    con.execute(
        "UPDATE workspaces SET opened_at_ms = ?1 WHERE id = ?2",
        params![now.max(top + 1), wid],
    )?;
    Ok(())
}

pub fn sources_json(con: &Connection, wid: &str) -> Result<Map<String, Value>> {
    let raw: Option<String> = con
        .query_row("SELECT sources FROM workspaces WHERE id = ?1", [wid], |r| r.get(0))
        .optional()?;
    let raw = raw.ok_or_else(|| AppError::not_found(format!("workspace {wid} not found")))?;
    Ok(serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default())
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
    let recorded = app.blocking(move |a| a.with(|con| sources_json(con, &w))).await?;
    let mut out = Vec::with_capacity(recorded.len());
    for (name, raw) in &recorded {
        let lock = app.sources.restore_lock(name);
        let _held = lock.lock().await;
        out.push(restore(app, name, raw).await);
    }
    Ok(out)
}

/// `switch`: make `wid` the active workspace (the UI is told first: a slow restore must not delay
/// its frame), then restore the sources it recorded and report each one's state.
pub async fn workspace_switch(app: &Arc<App>, wid: &str, actor: &str, created: bool) -> Result<Map<String, Value>> {
    let (w, who) = (wid.to_string(), actor.to_string());
    let (mut out, restore) = app.blocking(move |a| a.open_workspace(&w, &who, created)).await?;
    if restore {
        out.insert("sources".into(), Value::Array(restore_sources(app, wid).await?));
    }
    Ok(out)
}

// operations ---------------------------------------------------------------------------

impl App {
    fn refuse_deleting(&self, wid: &str) -> Result<()> {
        if self
            .deleting
            .lock()
            .map(|d| d.iter().any(|x| x == wid))
            .unwrap_or(false)
        {
            return Err(AppError::invalid(format!("{wid} is being deleted")));
        }
        Ok(())
    }

    /// `source_states`: the recorded sources' state, without connecting anything (no network).
    fn source_states(&self, con: &Connection, wid: &str) -> Result<Vec<Value>> {
        Ok(sources_json(con, wid)?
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

    fn switch_result(&self, con: &Connection, info: &WorkspaceInfo, previous: &str) -> Result<Map<String, Value>> {
        let threads: Vec<Value> = self
            .open_threads(con, &info.id)?
            .into_iter()
            .take(OPEN_THREADS_SHOWN)
            .collect();
        let sources = self.source_states(con, &info.id)?;
        let mut out = Map::new();
        out.insert("workspace".into(), info.to_json());
        out.insert("previous".into(), json!(previous));
        out.insert("counts".into(), info.counts_json());
        out.insert("open_threads".into(), Value::Array(threads));
        out.insert("sources".into(), Value::Array(sources));
        Ok(out)
    }

    pub fn workspace_create(&self, title: &str, question: Option<&str>, actor: &str) -> Result<Map<String, Value>> {
        let info = self.with(|con| create_row(con, title, question, self.now_ms()))?;
        // a new workspace has recorded no sources: there is nothing to restore
        Ok(self.open_workspace(&info.id, actor, true)?.0)
    }

    /// The store half of `switch`: make `wid` active and answer with its recorded sources'
    /// states. `.1`: whether the caller is to restore them ([`workspace_switch`]): false for a
    /// no-op switch to the active workspace, which reports the sources as they are.
    fn open_workspace(&self, wid: &str, actor: &str, created: bool) -> Result<(Map<String, Value>, bool)> {
        let previous = self.active();
        let info = self.with(|con| get(con, wid))?;
        self.refuse_deleting(wid)?;
        if wid == previous && !created {
            return Ok((self.with(|con| self.switch_result(con, &info, &previous))?, false));
        }
        let info = self.tx(|tx| {
            let info = if info.archived {
                update_row(tx, wid, None, None, Some(false))?
            } else {
                info
            };
            self.log.append(
                tx,
                wid,
                actor,
                "workspace.opened",
                Some(wid),
                json!({"title": info.title, "question": info.question, "created": created, "from": previous}),
            )?;
            mark_opened(tx, wid, self.now_ms())?;
            Ok(info)
        })?;
        let _ = info;
        self.set_active(wid);
        self.with(|con| {
            self.notify_workspace(con)?;
            let mut out = self.switch_result(con, &get(con, wid)?, &previous)?;
            if created {
                out.insert("created".into(), json!(true));
            }
            Ok((out, true))
        })
    }

    pub fn workspace_update(
        &self,
        wid: &str,
        title: Option<&str>,
        question: Option<&str>,
        archived: Option<bool>,
        actor: &str,
    ) -> Result<WorkspaceInfo> {
        let before = self.with(|con| get(con, wid))?;
        if archived == Some(true) && before.kind == "charts" {
            return Err(AppError::invalid(
                "the Charts workspace is persistent and cannot be archived",
            ));
        }
        if archived == Some(true) && wid == self.active() {
            return Err(AppError::invalid(format!(
                "{wid} is the active workspace and cannot be archived: switch to another one first \
                 (workspace_create or workspace_switch)"
            )));
        }
        self.refuse_deleting(wid)?;
        let (info, changed) = self.tx(|tx| {
            let info = update_row(tx, wid, title, question, archived)?;
            let mut changed = Map::new();
            if info.title != before.title {
                changed.insert("title".into(), json!(info.title));
            }
            if info.question != before.question {
                changed.insert("question".into(), json!(info.question));
            }
            if info.archived != before.archived {
                changed.insert("archived".into(), json!(info.archived));
            }
            if !changed.is_empty() {
                self.log.append(
                    tx,
                    wid,
                    actor,
                    "workspace.updated",
                    Some(wid),
                    Value::Object(changed.clone()),
                )?;
            }
            Ok((info, !changed.is_empty()))
        })?;
        if changed {
            self.with(|con| self.notify_workspace(con))?;
        }
        // the event moved last_activity_ms
        self.with(|con| get(con, &info.id))
    }

    pub fn workspace_list(
        &self,
        include_archived: bool,
        limit: Option<usize>,
    ) -> Result<(String, Vec<WorkspaceInfo>, usize)> {
        let rows = self.with(|con| list(con, include_archived))?;
        let n = rows.len();
        let shown: Vec<WorkspaceInfo> = match limit {
            Some(l) => rows.into_iter().take(l).collect(),
            None => rows,
        };
        let more = n - shown.len();
        Ok((self.active(), shown, more))
    }

    /// Open an investigation seeded with a copy of Charts panel `panel_id`, and switch to it.
    pub fn workspace_promote(&self, panel_id: &str, actor: &str) -> Result<(Map<String, Value>, String)> {
        let (info, copy) = self.tx(|tx| {
            let panel = panels::get(tx, panel_id)?;
            let owner = panels::owner(tx, panel_id)?.unwrap_or_default();
            let owner = get(tx, &owner)?;
            if owner.kind != "charts" {
                return Err(AppError::invalid(format!(
                    "{panel_id} is not on the Charts page; only a charts panel is promoted"
                )));
            }
            let info = create_row(
                tx,
                &cut(&panel.question, TITLE_MAX),
                Some(&cut(&panel.question, QUESTION_MAX)),
                self.now_ms(),
            )?;
            let copy = panels::create(
                tx,
                &info.id,
                &panel.question,
                &panel.spec,
                &panel.dataset_ids,
                self.now_ms(),
            )?;
            self.log.append(
                tx,
                &info.id,
                actor,
                "panel.created",
                Some(&copy.id),
                json!({"question": copy.question, "promoted_from": panel_id}),
            )?;
            Ok((info, copy))
        })?;
        // a new workspace has recorded no sources: there is nothing to restore
        let (out, _) = self.open_workspace(&info.id, actor, true)?;
        Ok((out, copy.id))
    }

    pub fn workspace_delete(&self, wid: &str, confirm: Option<&str>, actor: &str) -> Result<Value> {
        let info = self.with(|con| get(con, wid))?;
        if info.kind == "charts" {
            return Err(AppError::invalid(
                "the Charts workspace is persistent and cannot be deleted",
            ));
        }
        if wid == self.active() {
            return Err(AppError::invalid(format!(
                "{wid} is the active workspace and cannot be deleted: switch to another one first, then archive it"
            )));
        }
        if !info.archived {
            return Err(AppError::invalid(format!(
                "{wid} is not archived: archive it first (workspace_update archived=true); \
                 only an archived workspace can be deleted"
            )));
        }
        self.refuse_deleting(wid)?;
        if confirm != Some(wid) {
            let lineage = crate::datasets::lineage(self)?;
            let plan = self.with(|con| sweep_plan(con, wid, &lineage))?;
            let cited = plan.citations();
            return Err(AppError::invalid(format!(
                "deleting {wid} {} is irreversible{}: pass confirm={} to go ahead",
                pyjson::repr_str(&info.title),
                if cited.is_empty() {
                    String::new()
                } else {
                    format!("; {cited}")
                },
                pyjson::repr_str(wid)
            )));
        }
        if let Ok(mut d) = self.deleting.lock() {
            d.push(wid.to_string());
        }
        let result: Result<(SweepPlan, Value)> = (|| {
            let lineage = crate::datasets::lineage(self)?;
            let plan = self.with(|con| sweep_plan(con, wid, &lineage))?;
            self.compute.kernels.shutdown(wid);
            for node in &plan.code_nodes {
                self.code_remove_run_dir(node);
            }
            let datasets = crate::datasets::delete_many(self, &plan.datasets_removed)?;
            let active = self.active();
            let removed = self.tx(|tx| {
                let now = get(tx, wid)?;
                if !now.archived || wid == self.active() {
                    return Err(AppError::invalid(format!(
                        "{wid} was reopened while it was being deleted; kept"
                    )));
                }
                let rows = sweep_delete_rows(tx, wid, &plan.owned)?;
                let removed = json!({
                    "panels": rows["panels"], "objects": rows["objects"], "events": rows["events"],
                    "datasets": datasets, "run_dirs": plan.code_nodes.len(),
                    "catalog_pointers": rows["catalog_findings"] + rows["catalog_binding_gaps"],
                    "edges_elsewhere": rows["graph_edges_elsewhere"],
                });
                self.log.append(
                    tx,
                    &active,
                    actor,
                    "workspace.deleted",
                    Some(wid),
                    json!({"title": info.title, "removed": removed}),
                )?;
                Ok(removed)
            })?;
            Ok((plan, removed))
        })();
        if let Ok(mut d) = self.deleting.lock() {
            d.retain(|x| x != wid);
        }
        let (plan, removed) = result?;
        self.with(|con| self.notify_workspace(con))?;
        Ok(json!({
            "deleted": wid,
            "title": info.title,
            "removed": removed,
            "datasets_kept": plan.datasets_kept,
            "cited_by": plan.cited_by.iter().take(CITED_SHOWN).collect::<Vec<_>>(),
            "cited_by_total": plan.cited_by.len(),
        }))
    }

    // panels ------------------------------------------------------------------------------

    pub fn close_panel(&self, wid: &str, panel_id: &str, actor: &str) -> Result<Panel> {
        self.tx(|tx| close_panel_in(self, tx, wid, panel_id, actor, json!({})))
    }

    pub fn reopen_panel(&self, wid: &str, panel_id: &str, actor: &str) -> Result<Panel> {
        self.tx(|tx| {
            let p = panels::get(tx, panel_id)?;
            if !p.closed {
                return Ok(p);
            }
            let p = panels::set_closed(tx, wid, panel_id, false)?;
            self.log
                .append(tx, wid, actor, "panel.reopened", Some(&p.id), json!({}))?;
            Ok(p)
        })
    }

    /// Close every open group, then every open panel of `wid`.
    pub fn close_all(&self, wid: &str, actor: &str) -> Result<Value> {
        self.tx(|tx| {
            let groups: Vec<Value> = objects::list(tx, wid, "panel_group", true)?
                .into_iter()
                .filter(|g| !pyjson::truthy(g.get("closed")))
                .collect();
            let before = panels::list(tx, wid, false)?.len();
            for g in &groups {
                let gid = g["id"].as_str().unwrap_or_default().to_string();
                for role in g.get("roles").and_then(Value::as_array).cloned().unwrap_or_default() {
                    if let Some(pid) = role.get("panel").and_then(Value::as_str)
                        && !panels::get(tx, pid)?.closed
                    {
                        close_panel_in(self, tx, wid, pid, actor, json!({"group": gid}))?;
                    }
                }
                let mut g2 = g.clone();
                g2["closed"] = json!(true);
                objects::update(tx, wid, &gid, &g2)?;
                self.log
                    .append(tx, wid, actor, "panel_group.closed", Some(&gid), json!({}))?;
            }
            for p in panels::list(tx, wid, false)? {
                close_panel_in(self, tx, wid, &p.id, actor, json!({}))?;
            }
            Ok(json!({"panels_closed": before, "groups_closed": groups.len()}))
        })
    }

    /// The workspace `obj_id` belongs to for a close/reopen: the Charts page for a Charts
    /// panel, else the active workspace (a foreign id then gets the wrong-workspace refusal).
    pub fn owner_pin(&self, con: &Connection, obj_id: &str) -> Result<String> {
        let charts = ensure_charts(con, self.now_ms())?.id;
        let owner = match panels::owner(con, obj_id)? {
            Some(o) => Some(o),
            None => objects::owner(con, obj_id)?,
        };
        Ok(if owner.as_deref() == Some(charts.as_str()) {
            charts
        } else {
            self.active()
        })
    }

    // reads -------------------------------------------------------------------------------

    pub fn open_threads(&self, con: &Connection, wid: &str) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        for tid in open_thread_ids(con, wid)? {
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
        self.with(|con| {
            let info = get(con, wid)?;
            let all_findings = objects::list(con, wid, "finding", true)?;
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
            let mut all_hyps = objects::hypotheses(con, wid)?;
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
            let open_threads = self.open_threads(con, wid)?;
            let panel_rows: Vec<Value> = panels::list(con, wid, false)?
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
            let closed: Vec<Value> = panels::list(con, wid, true)?
                .iter()
                .filter(|p| p.closed)
                .map(|p| json!({"id": p.id, "question": p.question}))
                .collect();
            let groups: Vec<Value> = objects::list(con, wid, "panel_group", true)?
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
            let code: Vec<Value> = objects::list(con, wid, "code", true)?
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
            out.insert(
                "workspace".into(),
                json!({"id": info.id, "title": info.title, "question": info.question, "kind": info.kind}),
            );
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

    /// `workspace_activity`.
    pub fn activity(&self, wid: &str, since: Option<i64>, limit: i64) -> Result<Value> {
        self.with(|con| {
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

    /// `/api/workspace`: the active workspace's state for the UI.
    pub fn snapshot(&self, wid: &str) -> Result<Value> {
        self.with(|con| {
            let info = get(con, wid)?;
            let open: Vec<Value> = panels::list(con, wid, false)?.iter().map(Panel::to_json).collect();
            let closed: Vec<Value> = panels::list(con, wid, true)?
                .iter()
                .filter(|p| p.closed)
                .map(Panel::to_json)
                .collect();
            let groups = objects::list(con, wid, "panel_group", true)?;
            let closed_groups: Vec<Value> = groups
                .iter()
                .filter(|g| pyjson::truthy(g.get("closed")))
                .map(|g| json!({"id": g["id"], "kind": g["kind"], "key": g["key"], "panels": group_panels(g)}))
                .collect();
            let code: Vec<Value> = objects::list(con, wid, "code", true)?.iter().map(code_brief).collect();
            let seqs: HashMap<String, i64> = self.log.message_seqs(con, wid)?.into_iter().collect();
            let mut threads = objects::threads(con, wid)?;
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
                "annotations": objects::list(con, wid, "annotation", false)?,
                "hypotheses": objects::hypotheses(con, wid)?,
                "findings": objects::list(con, wid, "finding", true)?,
                "gaps": objects::list(con, wid, "gap", true)?,
                "groups": groups.iter().filter(|g| !pyjson::truthy(g.get("closed"))).collect::<Vec<_>>(),
                "closed_panels": closed,
                "closed_groups": closed_groups,
                "code": code,
                "threads": threads,
                "last_seq": self.log.last_seq(con)?,
                "workspace": {
                    "id": info.id, "title": info.title, "question": info.question,
                    "archived": info.archived, "kind": info.kind, "created_at_ms": info.created_at_ms,
                },
            }))
        })
    }
}

fn close_panel_in(app: &App, tx: &Tx<'_>, wid: &str, panel_id: &str, actor: &str, payload: Value) -> Result<Panel> {
    let p = panels::set_closed(tx, wid, panel_id, true)?;
    app.log.append(tx, wid, actor, "panel.closed", Some(&p.id), payload)?;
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

// the reference sweep -------------------------------------------------------------------

pub struct SweepPlan {
    pub owned: BTreeSet<String>,
    pub code_nodes: Vec<String>,
    pub datasets_removed: Vec<String>,
    pub datasets_kept: Vec<String>,
    pub cited_by: Vec<String>,
}

impl SweepPlan {
    pub fn citations(&self) -> String {
        if self.cited_by.is_empty() {
            return String::new();
        }
        let shown = self
            .cited_by
            .iter()
            .take(CITED_SHOWN)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        let more = self.cited_by.len() as i64 - CITED_SHOWN as i64;
        format!(
            "objects outside it cite its objects and will point at nothing ({shown}{})",
            if more > 0 {
                format!("; and {more} more")
            } else {
                String::new()
            }
        )
    }
}

fn strings(v: &Value, out: &mut HashSet<String>) {
    match v {
        Value::String(s) => {
            out.insert(s.clone());
        }
        Value::Object(o) => o.values().for_each(|x| strings(x, out)),
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        _ => {}
    }
}

fn json_strings(texts: &[Option<String>]) -> HashSet<String> {
    let mut out = HashSet::new();
    for t in texts.iter().flatten() {
        match serde_json::from_str::<Value>(t) {
            Ok(v) => strings(&v, &mut out),
            Err(_) => {
                out.insert(t.clone());
            }
        }
    }
    out
}

fn id_order(i: &str) -> (String, i64) {
    let head = i.trim_end_matches(|c: char| c.is_ascii_digit());
    let tail = &i[head.len()..];
    (head.to_string(), tail.parse().unwrap_or(-1))
}

pub fn sweep_plan(con: &Connection, wid: &str, lineage: &HashMap<String, Vec<String>>) -> Result<SweepPlan> {
    let mut owned = BTreeSet::new();
    let mut code_nodes = Vec::new();
    let mut mine: HashSet<String> = HashSet::new();
    {
        let mut st = con.prepare("SELECT id, spec, dataset_ids FROM panels WHERE workspace = ?1")?;
        let rows = st.query_map([wid], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)))?;
        for r in rows {
            let (id, spec, ids): (String, Option<String>, Option<String>) = r?;
            owned.insert(id);
            mine.extend(json_strings(&[spec, ids]));
        }
        let mut st = con.prepare("SELECT id, kind, anchor, data FROM objects WHERE workspace = ?1 ORDER BY rowid")?;
        let rows = st.query_map([wid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get(3)?,
            ))
        })?;
        for r in rows {
            let (id, kind, anchor, data): (String, String, Option<String>, Option<String>) = r?;
            if kind == "code" {
                code_nodes.push(id.clone());
            }
            owned.insert(id);
            mine.extend(json_strings(&[data]));
            if let Some(a) = anchor {
                mine.insert(a);
            }
        }
        let mut st = con.prepare("SELECT object_id, payload FROM events WHERE workspace = ?1")?;
        for r in st.query_map([wid], |r| Ok((r.get::<_, Option<String>>(0)?, r.get(1)?)))? {
            let (oid, payload): (Option<String>, Option<String>) = r?;
            mine.extend(json_strings(&[payload]));
            if let Some(o) = oid {
                mine.insert(o);
            }
        }
    }
    let mut cited_by = Vec::new();
    let mut elsewhere: HashSet<String> = HashSet::new();
    let mut note = |referrer: String, where_: String, s: HashSet<String>, elsewhere: &mut HashSet<String>| {
        let mut hits: Vec<&String> = s.iter().filter(|x| owned.contains(*x)).collect();
        hits.sort();
        if !hits.is_empty() {
            cited_by.push(format!(
                "{referrer} in {where_} cites {}",
                hits.iter().map(|h| h.as_str()).collect::<Vec<_>>().join(", ")
            ));
        }
        elsewhere.extend(s);
    };
    {
        let mut st = con.prepare("SELECT id, workspace, spec, dataset_ids FROM panels WHERE workspace != ?1")?;
        let rows: Vec<(String, String, Option<String>, Option<String>)> = st
            .query_map([wid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, other, spec, ids) in rows {
            note(id, other, json_strings(&[spec, ids]), &mut elsewhere);
        }
        let mut st =
            con.prepare("SELECT id, workspace, anchor, data FROM objects WHERE workspace != ?1 ORDER BY rowid")?;
        let rows: Vec<(String, String, Option<String>, Option<String>)> = st
            .query_map([wid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, other, anchor, data) in rows {
            let mut s = json_strings(&[data]);
            if let Some(a) = anchor {
                s.insert(a);
            }
            note(id, other, s, &mut elsewhere);
        }
        let mut st = con.prepare("SELECT workspace, from_id, to_id, relation FROM edge WHERE workspace != ?1")?;
        let rows: Vec<(String, String, String, String)> = st
            .query_map([wid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (other, frm, to, rel) in rows {
            note(
                format!("graph edge {frm} {rel} {to}"),
                other,
                [frm.clone(), to.clone()].into_iter().collect(),
                &mut elsewhere,
            );
        }
        let mut st = con.prepare("SELECT object_id, payload FROM events WHERE workspace != ?1")?;
        let rows: Vec<(Option<String>, Option<String>)> = st
            .query_map([wid], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (oid, payload) in rows {
            elsewhere.extend(json_strings(&[payload]));
            if let Some(o) = oid {
                elsewhere.insert(o);
            }
        }
        for (table, what) in [("lessons", "lesson"), ("catalog_proposals", "catalog proposal")] {
            let mut st = con.prepare(&format!("SELECT id, data FROM {table}"))?;
            let rows: Vec<(String, Option<String>)> = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (id, data) in rows {
                note(
                    format!("{what} {id}"),
                    "the retrospective".into(),
                    json_strings(&[data]),
                    &mut elsewhere,
                );
            }
        }
    }
    let mut removed: HashSet<String> = mine
        .iter()
        .filter(|d| lineage.contains_key(*d) && !elsewhere.contains(*d))
        .cloned()
        .collect();
    loop {
        let needed: HashSet<String> = lineage
            .iter()
            .filter(|(d, _)| !removed.contains(*d))
            .flat_map(|(_, ps)| ps.iter().cloned())
            .filter(|p| removed.contains(p))
            .collect();
        if needed.is_empty() {
            break;
        }
        removed.retain(|d| !needed.contains(d));
    }
    let mut kept: Vec<String> = mine
        .iter()
        .filter(|d| lineage.contains_key(*d) && !removed.contains(*d))
        .cloned()
        .collect();
    let mut removed: Vec<String> = removed.into_iter().collect();
    removed.sort_by_key(|i| id_order(i));
    kept.sort_by_key(|i| id_order(i));
    Ok(SweepPlan {
        owned,
        code_nodes,
        datasets_removed: removed,
        datasets_kept: kept,
        cited_by,
    })
}

fn sweep_delete_rows(con: &Connection, wid: &str, owned: &BTreeSet<String>) -> Result<HashMap<&'static str, i64>> {
    let ids = pyjson::dumps(&json!(owned.iter().collect::<Vec<_>>()));
    let mut counts = HashMap::new();
    let steps: [(&str, &str, Vec<&str>); 10] = [
        (
            "catalog_findings",
            "DELETE FROM catalog_findings WHERE finding_id IN (SELECT value FROM json_each(?1))",
            vec![&ids],
        ),
        (
            "catalog_binding_gaps",
            "DELETE FROM catalog_binding_gaps WHERE gap_id IN (SELECT value FROM json_each(?1))",
            vec![&ids],
        ),
        (
            "panel_data",
            "DELETE FROM panel_data WHERE panel_id IN (SELECT id FROM panels WHERE workspace = ?1)",
            vec![wid],
        ),
        ("panels", "DELETE FROM panels WHERE workspace = ?1", vec![wid]),
        ("objects", "DELETE FROM objects WHERE workspace = ?1", vec![wid]),
        ("graph_nodes", "DELETE FROM node WHERE workspace = ?1", vec![wid]),
        ("graph_edges", "DELETE FROM edge WHERE workspace = ?1", vec![wid]),
        (
            "graph_edges_elsewhere",
            "DELETE FROM edge WHERE from_id IN (SELECT value FROM json_each(?1)) OR to_id IN (SELECT value FROM json_each(?2))",
            vec![&ids, &ids],
        ),
        ("events", "DELETE FROM events WHERE workspace = ?1", vec![wid]),
        ("workspaces", "DELETE FROM workspaces WHERE id = ?1", vec![wid]),
    ];
    for (key, sql, args) in steps {
        let n = con.execute(sql, rusqlite::params_from_iter(args))?;
        counts.insert(key, n as i64);
    }
    Ok(counts)
}
