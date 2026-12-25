//! The `workspace.db` schema (port of `workspace/db.py`): workspace objects and the event log.
//!
//! The tables, columns and constraints are the Python daemon's, so the file carries over at the
//! switch (spec section 7.2, decision 3). Only the end state is created: the Rust daemon starts
//! on a data dir of its own (spec section 7), so no pre-workspace migration applies. The catalog
//! (`catalog.db`, ATTACHed as `catalog` in Python) comes with the catalog port (P4).

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use rusqlite::Connection;

use crate::SqliteDb;

pub const EVENTS_DDL: &str = "CREATE TABLE IF NOT EXISTS events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    ts_ms INTEGER NOT NULL,
    actor TEXT NOT NULL CHECK (actor IN ('claude', 'user', 'system', 'code')),
    type TEXT NOT NULL,
    object_id TEXT,
    klass TEXT NOT NULL CHECK (klass IN ('intentional', 'ambient', 'internal')),
    payload TEXT NOT NULL,
    workspace TEXT NOT NULL DEFAULT 'w1'
)";

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS counters (prefix TEXT PRIMARY KEY, n INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS panels (
    id TEXT PRIMARY KEY,
    question TEXT NOT NULL CHECK (length(trim(question)) > 0),
    status TEXT NOT NULL DEFAULT 'open',
    spec TEXT NOT NULL,
    dataset_ids TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    answered_by TEXT,
    closed INTEGER NOT NULL DEFAULT 0,
    workspace TEXT NOT NULL DEFAULT 'w1'
);
CREATE TABLE IF NOT EXISTS panel_data (
    panel_id TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    provenance TEXT NOT NULL,
    semantics TEXT NOT NULL,
    series TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS consumers (
    name TEXT PRIMARY KEY,
    cursor INTEGER NOT NULL DEFAULT 0,
    heartbeat_ms INTEGER
);
CREATE TABLE IF NOT EXISTS objects (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    anchor TEXT,
    deleted INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    data TEXT NOT NULL,
    workspace TEXT NOT NULL DEFAULT 'w1'
);
CREATE INDEX IF NOT EXISTS objects_kind ON objects (kind, anchor);
CREATE TABLE IF NOT EXISTS catalog_binding_gaps (
    level TEXT NOT NULL,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    role TEXT NOT NULL,
    gap_id TEXT NOT NULL,
    PRIMARY KEY (level, source, kind, key, role)
);
CREATE TABLE IF NOT EXISTS operating_profiles (
    id TEXT NOT NULL UNIQUE,
    source TEXT NOT NULL,
    expr TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('ok', 'failed')),
    computed_at_ms INTEGER NOT NULL,
    data TEXT,
    error TEXT,
    failed_at_ms INTEGER,
    PRIMARY KEY (source, expr)
);
CREATE TABLE IF NOT EXISTS catalog_findings (
    source TEXT NOT NULL,
    metric TEXT NOT NULL,
    kind TEXT NOT NULL,
    finding_id TEXT NOT NULL,
    PRIMARY KEY (source, metric, kind)
);
CREATE TABLE IF NOT EXISTS label_listings (
    source TEXT NOT NULL,
    label TEXT NOT NULL,
    metric TEXT NOT NULL DEFAULT '',
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    label_values TEXT NOT NULL,
    truncated INTEGER NOT NULL,
    ts_ms INTEGER NOT NULL,
    PRIMARY KEY (source, label, metric, start_ms, end_ms)
);
CREATE TABLE IF NOT EXISTS sources (
    name TEXT PRIMARY KEY,
    spec TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS workspace_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS workspaces (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL CHECK (length(trim(title)) > 0),
    question TEXT,
    created_at_ms INTEGER NOT NULL,
    opened_at_ms INTEGER NOT NULL,
    archived INTEGER NOT NULL DEFAULT 0,
    settings TEXT NOT NULL DEFAULT '{}',
    sources TEXT NOT NULL DEFAULT '{}',
    kind TEXT NOT NULL DEFAULT 'investigation' CHECK (kind IN ('investigation', 'charts'))
);
CREATE TABLE IF NOT EXISTS lessons (
    id TEXT PRIMARY KEY,
    workspace TEXT NOT NULL,
    data TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS node (
    workspace TEXT NOT NULL,
    id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN
        ('symptom', 'hypothesis', 'assumption', 'finding', 'evidence', 'gap')),
    status TEXT NOT NULL,
    PRIMARY KEY (workspace, id)
);
CREATE TABLE IF NOT EXISTS edge (
    workspace TEXT NOT NULL,
    from_id TEXT NOT NULL,
    to_id TEXT NOT NULL,
    relation TEXT NOT NULL CHECK (relation IN
        ('supports', 'refutes', 'depends_on', 'explains', 'blocked_by')),
    PRIMARY KEY (workspace, from_id, to_id, relation)
);
CREATE TABLE IF NOT EXISTS catalog_proposals (
    id TEXT PRIMARY KEY,
    workspace TEXT NOT NULL,
    data TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS panels_workspace ON panels (workspace);
CREATE INDEX IF NOT EXISTS objects_workspace ON objects (workspace, kind, anchor);
CREATE INDEX IF NOT EXISTS events_workspace ON events (workspace, seq);
";

/// Workspace w1 exists from the start; its creation time is the clock's.
fn seed_w1(con: &Connection, now_ms: i64) -> Result<()> {
    con.execute_batch("BEGIN IMMEDIATE")?;
    let r = (|| -> Result<()> {
        let exists: bool = con.query_row("SELECT EXISTS (SELECT 1 FROM workspaces LIMIT 1)", [], |r| r.get(0))?;
        if !exists {
            con.execute(
                "INSERT INTO workspaces (id, title, created_at_ms, opened_at_ms, settings) \
                 VALUES ('w1', 'Workspace 1', ?1, ?1, '{}')",
                [now_ms],
            )?;
        }
        con.execute(
            "INSERT INTO counters VALUES ('w', 1) ON CONFLICT DO UPDATE SET n = MAX(n, 1)",
            [],
        )?;
        Ok(())
    })();
    match r {
        Ok(()) => Ok(con.execute_batch("COMMIT")?),
        Err(e) => {
            let _ = con.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// Open (creating) `workspace.db` at `path`; `now_ms` stamps a fresh w1.
pub fn open(path: &Path, now_ms: i64) -> Result<Arc<SqliteDb>> {
    open_attached(path, &[], now_ms, |_| Ok(()))
}

/// `open`, with `attach` (schema name, file) ATTACHed to every connection and `extra` run once
/// after the workspace schema (the catalog creates its tables in its schema there).
pub fn open_attached(
    path: &Path,
    attach: &[(&str, std::path::PathBuf)],
    now_ms: i64,
    extra: impl FnOnce(&Connection) -> Result<()>,
) -> Result<Arc<SqliteDb>> {
    SqliteDb::open(path, attach, |con| {
        // every setup step is idempotent; NORMAL never corrupts a WAL database
        con.pragma_update(None, "synchronous", "NORMAL")?;
        con.execute_batch(EVENTS_DDL)?;
        con.execute_batch(SCHEMA)?;
        seed_w1(con, now_ms)?;
        con.pragma_update(None, "synchronous", "FULL")?;
        extra(con)
    })
}

/// `next_id(prefix)`: the per-kind counter (d, p, h, f, w, ...), shared by every workspace.
pub fn next_id(con: &Connection, prefix: &str) -> Result<String> {
    let n: i64 = con.query_row(
        "INSERT INTO counters (prefix, n) VALUES (?1, 1) \
         ON CONFLICT (prefix) DO UPDATE SET n = n + 1 RETURNING n",
        [prefix],
        |r| r.get(0),
    )?;
    Ok(format!("{prefix}{n}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_twice_and_counts_ids_per_kind() {
        let dir = std::env::temp_dir().join(format!("tn-store-ws-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = open(&dir.join("workspace.db"), 7).unwrap();
        let ids = db
            .with(|c| anyhow::Ok((next_id(c, "p")?, next_id(c, "p")?, next_id(c, "w")?)))
            .unwrap();
        assert_eq!(ids, ("p1".into(), "p2".into(), "w2".into()));
        drop(db);
        let again = open(&dir.join("workspace.db"), 9).unwrap();
        let created: i64 = again
            .with(|c| {
                anyhow::Ok(c.query_row("SELECT created_at_ms FROM workspaces WHERE id = 'w1'", [], |r| r.get(0))?)
            })
            .unwrap();
        assert_eq!(created, 7);
    }
}
