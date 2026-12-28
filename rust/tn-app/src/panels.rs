//! Panels in a workspace's file (port of `workspace/store.py`). `con` is always a connection to
//! one workspace's file: a panel of another workspace is not there (not found). Every write
//! records the datasets the panel draws (`crate::refs`).

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::error::{AppError, Result};

const COLS: &str = "id, question, status, spec, dataset_ids, created_at_ms, answered_by, closed";

#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    pub id: tn_model::ids::PanelId,
    pub question: String,
    pub status: String,
    pub spec: Value,
    /// the datasets it draws (column `dataset_ids`)
    pub datasets: Vec<String>,
    pub created_at_ms: i64,
    pub answered_by: Option<String>,
    pub closed: bool,
}

impl Panel {
    /// The first dataset it draws (the one most panels have); an error for a panel that draws none.
    pub fn dataset(&self) -> Result<&str> {
        self.datasets
            .first()
            .map(String::as_str)
            .ok_or_else(|| AppError::invalid(format!("panel {} draws no dataset", self.id)))
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "question": self.question,
            "status": self.status,
            "spec": self.spec,
            "datasets": self.datasets,
            "created_at_ms": self.created_at_ms,
            "answered_by": self.answered_by,
            "closed": self.closed,
        })
    }
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Panel> {
    let spec: String = r.get(3)?;
    let ids: String = r.get(4)?;
    let id: String = r.get(0)?;
    let id = tn_model::ids::PanelId::parse(&id)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))?;
    Ok(Panel {
        id,
        question: r.get(1)?,
        status: r.get(2)?,
        spec: serde_json::from_str(&spec).unwrap_or(Value::Null),
        datasets: serde_json::from_str(&ids).unwrap_or_default(),
        created_at_ms: r.get(5)?,
        answered_by: r.get(6)?,
        closed: r.get::<_, i64>(7)? != 0,
    })
}

pub fn create(
    app: &crate::app::App,
    con: &Connection,
    question: &str,
    spec: &Value,
    dataset_ids: &[String],
) -> Result<Panel> {
    if question.trim().is_empty() {
        return Err(AppError::invalid("every panel must answer an explicit question"));
    }
    let id = app.mint_id::<tn_model::ids::PanelId>();
    let p = Panel {
        id,
        question: question.trim().to_string(),
        status: "open".into(),
        spec: spec.clone(),
        datasets: dataset_ids.to_vec(),
        created_at_ms: app.now_ms(),
        answered_by: None,
        closed: false,
    };
    con.execute(
        "INSERT INTO panels (id, question, status, spec, dataset_ids, created_at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            p.id.as_str(),
            p.question,
            p.status,
            crate::pyjson::dumps(spec),
            crate::pyjson::dumps(&json!(p.datasets)),
            p.created_at_ms,
        ],
    )?;
    crate::refs::record(con, &p.id, &json!([spec, p.datasets]))?;
    Ok(p)
}

pub fn get(con: &Connection, panel_id: &str) -> Result<Panel> {
    con.query_row(&format!("SELECT {COLS} FROM panels WHERE id = ?1"), [panel_id], row)
        .optional()?
        .ok_or_else(|| AppError::not_found(format!("panel {panel_id} not found")))
}

/// Whether panel `panel_id` is in this workspace.
pub fn exists(con: &Connection, panel_id: &str) -> Result<bool> {
    Ok(
        con.query_row("SELECT EXISTS (SELECT 1 FROM panels WHERE id = ?1)", [panel_id], |r| {
            r.get(0)
        })?,
    )
}

pub fn list(con: &Connection, include_closed: bool) -> Result<Vec<Panel>> {
    let closed = if include_closed { "" } else { " WHERE closed = 0" };
    let mut st = con.prepare(&format!(
        "SELECT {COLS} FROM panels{closed} ORDER BY created_at_ms DESC, id DESC"
    ))?;
    let out = st.query_map([], row)?.collect::<rusqlite::Result<_>>()?;
    Ok(out)
}

fn require_here(con: &Connection, panel_id: &str) -> Result<()> {
    if exists(con, panel_id)? {
        Ok(())
    } else {
        Err(AppError::not_found(format!("panel {panel_id} not found")))
    }
}

pub fn set_closed(con: &Connection, panel_id: &str, closed: bool) -> Result<Panel> {
    require_here(con, panel_id)?;
    con.execute(
        "UPDATE panels SET closed = ?1 WHERE id = ?2",
        params![closed as i64, panel_id],
    )?;
    get(con, panel_id)
}

pub fn set_spec(con: &Connection, panel_id: &str, spec: &Value) -> Result<Panel> {
    require_here(con, panel_id)?;
    con.execute(
        "UPDATE panels SET spec = ?1 WHERE id = ?2",
        params![crate::pyjson::dumps(spec), panel_id],
    )?;
    let p = get(con, panel_id)?;
    crate::refs::replace(con, panel_id, &json!([spec, p.datasets]))?;
    Ok(p)
}
