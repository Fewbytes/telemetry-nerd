//! Reasoning objects as JSON rows of one table (port of `workspace/objects.py`): the `data`
//! column is the object as the Python model dumps it, so rows read back as the UI expects.
//! Soft deletes only.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::error::{AppError, Result};
use crate::panels::wrong_workspace;

pub fn owner(con: &Connection, obj_id: &str) -> Result<Option<String>> {
    Ok(con
        .query_row("SELECT workspace FROM objects WHERE id = ?1", [obj_id], |r| r.get(0))
        .optional()?)
}

fn parse(s: String) -> Value {
    serde_json::from_str(&s).unwrap_or(Value::Null)
}

/// Kind `kind` in workspace `wid` (None: every workspace), oldest first.
fn list_where(
    con: &Connection,
    kind: &str,
    wid: Option<&str>,
    anchor: Option<&str>,
    include_deleted: bool,
) -> Result<Vec<Value>> {
    let mut sql = String::from("SELECT data FROM objects WHERE kind = ?1");
    let mut args: Vec<String> = vec![kind.into()];
    if let Some(w) = wid {
        args.push(w.into());
        sql += &format!(" AND workspace = ?{}", args.len());
    }
    if let Some(a) = anchor {
        args.push(a.into());
        sql += &format!(" AND anchor = ?{}", args.len());
    }
    if !include_deleted {
        sql += " AND deleted = 0";
    }
    sql += " ORDER BY created_at_ms, CAST(substr(id, 2) AS INTEGER), rowid";
    let mut st = con.prepare(&sql)?;
    let rows = st
        .query_map(rusqlite::params_from_iter(args.iter()), |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows.into_iter().map(parse).collect())
}

pub fn list(con: &Connection, wid: &str, kind: &str, include_deleted: bool) -> Result<Vec<Value>> {
    list_where(con, kind, Some(wid), None, include_deleted)
}

pub fn get(con: &Connection, kind: &str, obj_id: &str) -> Result<Value> {
    con.query_row(
        "SELECT data FROM objects WHERE id = ?1 AND kind = ?2",
        params![obj_id, kind],
        |r| r.get::<_, String>(0),
    )
    .optional()?
    .map(parse)
    .ok_or_else(|| AppError::not_found(format!("{kind} {obj_id} not found")))
}

pub fn insert(con: &Connection, wid: &str, kind: &str, obj: &Value, anchor: Option<&str>) -> Result<()> {
    con.execute(
        "INSERT INTO objects (id, kind, anchor, deleted, created_at_ms, data, workspace) VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6)",
        params![
            obj["id"].as_str().unwrap_or_default(),
            kind,
            anchor,
            obj["created_at_ms"].as_i64().unwrap_or(0),
            serde_json::to_string(obj)?,
            wid
        ],
    )?;
    Ok(())
}

/// Store `obj` over its row; refused outside the object's own workspace.
pub fn update(con: &Connection, wid: &str, obj_id: &str, obj: &Value) -> Result<()> {
    if let Some(w) = owner(con, obj_id)?
        && w != wid
    {
        return Err(wrong_workspace(con, obj_id, &w));
    }
    let mut obj = obj.clone();
    if obj.get("evidence_for").is_some() {
        // read from graph edges; a stored copy would go stale
        obj["evidence_for"] = json!([]);
        obj["evidence_against"] = json!([]);
    }
    let deleted = crate::pyjson::truthy(obj.get("deleted"));
    con.execute(
        "UPDATE objects SET data = ?1, deleted = ?2 WHERE id = ?3",
        params![serde_json::to_string(&obj)?, deleted as i64, obj_id],
    )?;
    Ok(())
}

/// `evidence_for` / `evidence_against`: the finding nodes with a supports / refutes edge to
/// the hypothesis, in link order, in the hypothesis's workspace.
pub fn with_evidence(con: &Connection, mut h: Value) -> Result<Value> {
    let id = h["id"].as_str().unwrap_or_default().to_string();
    let mut st = con.prepare(
        "SELECT e.from_id, e.relation FROM edge e JOIN objects o ON o.id = e.to_id \
         AND o.workspace = e.workspace JOIN node n ON n.workspace = e.workspace \
         AND n.id = e.from_id AND n.kind = 'finding' \
         WHERE e.to_id = ?1 AND e.relation IN ('supports', 'refutes') ORDER BY e.rowid",
    )?;
    let rows: Vec<(String, String)> = st
        .query_map([&id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    h["evidence_for"] = json!(
        rows.iter()
            .filter(|(_, r)| r == "supports")
            .map(|(f, _)| f)
            .collect::<Vec<_>>()
    );
    h["evidence_against"] = json!(
        rows.iter()
            .filter(|(_, r)| r == "refutes")
            .map(|(f, _)| f)
            .collect::<Vec<_>>()
    );
    Ok(h)
}

pub fn hypotheses(con: &Connection, wid: &str) -> Result<Vec<Value>> {
    list(con, wid, "hypothesis", true)?
        .into_iter()
        .map(|h| with_evidence(con, h))
        .collect()
}

/// A thread with its messages (from any workspace: get by id is global).
pub fn thread(con: &Connection, obj_id: &str) -> Result<Value> {
    let mut t = get(con, "thread", obj_id)?;
    t["messages"] = Value::Array(list_where(con, "message", None, Some(obj_id), true)?);
    Ok(t)
}

pub fn threads(con: &Connection, wid: &str) -> Result<Vec<Value>> {
    list(con, wid, "thread", true)?
        .iter()
        .map(|t| thread(con, t["id"].as_str().unwrap_or_default()))
        .collect()
}
