//! SQLite persistence for T1 operating profiles (port of `catalog/profiles.py`): one row per
//! (source, profiled expression) in workspace.db `operating_profiles`.

use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::Result;

pub fn profile_id(source: &str, expr: &str) -> String {
    let h = Sha256::digest(format!("{source}\0{expr}").as_bytes());
    let hex: String = h.iter().map(|b| format!("{b:02x}")).collect();
    format!("op-{}", &hex[..12])
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProfileRow {
    pub id: String,
    pub source: String,
    pub expr: String,
    /// ok | failed
    pub status: String,
    pub computed_at_ms: i64,
    /// profile JSON (the last good one survives a later failure)
    pub data: Option<String>,
    pub error: Option<String>,
    pub failed_at_ms: Option<i64>,
}

const COLS: &str = "id, source, expr, status, computed_at_ms, data, error, failed_at_ms";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProfileRow> {
    Ok(ProfileRow {
        id: r.get(0)?,
        source: r.get(1)?,
        expr: r.get(2)?,
        status: r.get(3)?,
        computed_at_ms: r.get(4)?,
        data: r.get(5)?,
        error: r.get(6)?,
        failed_at_ms: r.get(7)?,
    })
}

pub fn get(con: &Connection, source: &str, expr: &str) -> Result<Option<ProfileRow>> {
    Ok(con
        .prepare_cached(&format!(
            "SELECT {COLS} FROM operating_profiles WHERE source = ? AND expr = ?"
        ))?
        .query_row(params![source, expr], row)
        .optional()?)
}

pub fn by_id(con: &Connection, pid: &str) -> Result<Option<ProfileRow>> {
    Ok(con
        .prepare_cached(&format!("SELECT {COLS} FROM operating_profiles WHERE id = ?"))?
        .query_row([pid], row)
        .optional()?)
}

pub fn put_ok(con: &Connection, source: &str, expr: &str, computed_at_ms: i64, data: &str) -> Result<String> {
    let pid = profile_id(source, expr);
    con.execute(
        &format!(
            "INSERT INTO operating_profiles ({COLS}) VALUES (?, ?, ?, 'ok', ?, ?, NULL, NULL) \
             ON CONFLICT (source, expr) DO UPDATE SET status = 'ok', \
             computed_at_ms = excluded.computed_at_ms, data = excluded.data, error = NULL, \
             failed_at_ms = NULL"
        ),
        params![pid, source, expr, computed_at_ms, data],
    )?;
    Ok(pid)
}

/// Record a failed attempt; a previous good profile keeps its data.
pub fn put_failed(con: &Connection, source: &str, expr: &str, at_ms: i64, error: &str) -> Result<()> {
    let pid = profile_id(source, expr);
    con.execute(
        "INSERT INTO operating_profiles (id, source, expr, status, computed_at_ms, data, \
         error, failed_at_ms) VALUES (?, ?, ?, 'failed', ?, NULL, ?, ?) \
         ON CONFLICT (source, expr) DO UPDATE SET status = 'failed', error = excluded.error, \
         failed_at_ms = excluded.failed_at_ms",
        params![pid, source, expr, at_ms, error, at_ms],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_as_python() {
        // hashlib.sha256(b"default\0up").hexdigest()[:12]
        let d = Sha256::digest(b"default\0up");
        let want: String = d.iter().map(|b| format!("{b:02x}")).collect::<String>()[..12].to_string();
        assert_eq!(profile_id("default", "up"), format!("op-{want}"));
    }
}
