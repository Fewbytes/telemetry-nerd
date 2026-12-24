//! Panels in workspace.db (port of `workspace/store.py`). Inserts and listings take the workspace
//! explicitly (the Python store reads its scope from a context pin); get by id reaches any
//! workspace (ids are global); updates are refused outside the panel's own workspace.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::error::{AppError, Result};

const COLS: &str = "id, question, status, spec, dataset_ids, created_at_ms, answered_by, closed";

#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    pub id: String,
    pub question: String,
    pub status: String,
    pub spec: Value,
    pub dataset_ids: Vec<String>,
    pub created_at_ms: i64,
    pub answered_by: Option<String>,
    pub closed: bool,
}

impl Panel {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "question": self.question,
            "status": self.status,
            "spec": self.spec,
            "dataset_ids": self.dataset_ids,
            "created_at_ms": self.created_at_ms,
            "answered_by": self.answered_by,
            "closed": self.closed,
        })
    }
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Panel> {
    let spec: String = r.get(3)?;
    let ids: String = r.get(4)?;
    Ok(Panel {
        id: r.get(0)?,
        question: r.get(1)?,
        status: r.get(2)?,
        spec: serde_json::from_str(&spec).unwrap_or(Value::Null),
        dataset_ids: serde_json::from_str(&ids).unwrap_or_default(),
        created_at_ms: r.get(5)?,
        answered_by: r.get(6)?,
        closed: r.get::<_, i64>(7)? != 0,
    })
}

/// `WrongWorkspace`: updating `obj_id` (in `wid`) from another workspace.
pub fn wrong_workspace(con: &Connection, obj_id: &str, wid: &str) -> AppError {
    let title: Option<String> = con
        .query_row("SELECT title FROM workspaces WHERE id = ?1", [wid], |r| r.get(0))
        .optional()
        .ok()
        .flatten();
    let named = match title {
        Some(t) if !t.is_empty() => format!("{wid} '{t}'"),
        _ => wid.to_string(),
    };
    AppError::WrongWorkspace {
        message: format!("{obj_id} belongs to workspace {named}; workspace_switch to it first"),
        workspace: wid.to_string(),
    }
}

pub fn create(
    con: &Connection,
    wid: &str,
    question: &str,
    spec: &Value,
    dataset_ids: &[String],
    now_ms: i64,
) -> Result<Panel> {
    if question.trim().is_empty() {
        return Err(AppError::invalid("every panel must answer an explicit question"));
    }
    let id = tn_store::workspace_db::next_id(con, "p")?;
    let p = Panel {
        id,
        question: question.trim().to_string(),
        status: "open".into(),
        spec: spec.clone(),
        dataset_ids: dataset_ids.to_vec(),
        created_at_ms: now_ms,
        answered_by: None,
        closed: false,
    };
    con.execute(
        "INSERT INTO panels (id, question, status, spec, dataset_ids, created_at_ms, workspace) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            p.id,
            p.question,
            p.status,
            crate::pyjson::dumps(spec),
            crate::pyjson::dumps(&json!(p.dataset_ids)),
            p.created_at_ms,
            wid
        ],
    )?;
    Ok(p)
}

pub fn owner(con: &Connection, panel_id: &str) -> Result<Option<String>> {
    Ok(con
        .query_row("SELECT workspace FROM panels WHERE id = ?1", [panel_id], |r| r.get(0))
        .optional()?)
}

pub fn get(con: &Connection, panel_id: &str) -> Result<Panel> {
    con.query_row(&format!("SELECT {COLS} FROM panels WHERE id = ?1"), [panel_id], row)
        .optional()?
        .ok_or_else(|| AppError::not_found(format!("panel {panel_id} not found")))
}

pub fn list(con: &Connection, wid: &str, include_closed: bool) -> Result<Vec<Panel>> {
    let closed = if include_closed { "" } else { " AND closed = 0" };
    let mut st = con.prepare(&format!(
        "SELECT {COLS} FROM panels WHERE workspace = ?1{closed} \
         ORDER BY created_at_ms DESC, CAST(substr(id, 2) AS INTEGER) DESC"
    ))?;
    let out = st.query_map([wid], row)?.collect::<rusqlite::Result<_>>()?;
    Ok(out)
}

fn require_here(con: &Connection, wid: &str, panel_id: &str) -> Result<()> {
    match owner(con, panel_id)? {
        None => Err(AppError::not_found(format!("panel {panel_id} not found"))),
        Some(w) if w != wid => Err(wrong_workspace(con, panel_id, &w)),
        Some(_) => Ok(()),
    }
}

pub fn set_closed(con: &Connection, wid: &str, panel_id: &str, closed: bool) -> Result<Panel> {
    require_here(con, wid, panel_id)?;
    con.execute(
        "UPDATE panels SET closed = ?1 WHERE id = ?2",
        params![closed as i64, panel_id],
    )?;
    get(con, panel_id)
}

pub fn set_spec(con: &Connection, wid: &str, panel_id: &str, spec: &Value) -> Result<Panel> {
    require_here(con, wid, panel_id)?;
    con.execute(
        "UPDATE panels SET spec = ?1 WHERE id = ?2",
        params![crate::pyjson::dumps(spec), panel_id],
    )?;
    get(con, panel_id)
}
