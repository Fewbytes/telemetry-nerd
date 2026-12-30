//! A workspace's own file, `workspaces/<wid>/workspace.db` (design-docs/workspace-scoping.md
//! section 7): its panels, objects, debugging graph, event log (seq per workspace), delivery
//! cursors, dataset references, cross-workspace citations, settings and recorded sources.
//!
//! **Isolation by construction:** no table here has a workspace column. A connection opened on
//! one workspace's file cannot see another's rows. `daemon.db` (as `daemon`) and `catalog.db`
//! (as `catalog`) are ATTACHed to every connection, so global tables (`sources`, `lessons`, the
//! registry, ...) resolve by name; their names never repeat a workspace table's, except `events`,
//! which here is the workspace's log (the global one is `daemon.events`).
//!
//! Connections come from [`crate::pool`]: per thread, cached by path, never shared.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::Connection;

pub const EVENTS_DDL: &str = "CREATE TABLE IF NOT EXISTS events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    ts_ms INTEGER NOT NULL,
    actor TEXT NOT NULL CHECK (actor IN ('claude', 'user', 'system', 'code')),
    type TEXT NOT NULL,
    object_id TEXT,
    klass TEXT NOT NULL CHECK (klass IN ('intentional', 'ambient', 'internal')),
    payload TEXT NOT NULL
)";

/// Who each message (an intentional event) is for, and who got it (design-docs/
/// workspace-scoping.md section 9): a row per agent bound to the workspace when it was sent, else
/// one for the unowned pool (`*`); `delivered_ms` is set once that agent got it (a pool message
/// taken by an agent becomes that agent's delivered row).
pub const DELIVERIES_DDL: &str = "CREATE TABLE IF NOT EXISTS deliveries (
    seq INTEGER NOT NULL,
    agent TEXT NOT NULL,
    delivered_ms INTEGER,
    PRIMARY KEY (seq, agent)
)";

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS panels (
    id TEXT PRIMARY KEY,
    question TEXT NOT NULL CHECK (length(trim(question)) > 0),
    status TEXT NOT NULL DEFAULT 'open',
    spec TEXT NOT NULL,
    dataset_ids TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    answered_by TEXT,
    closed INTEGER NOT NULL DEFAULT 0,
    promoted_from TEXT UNIQUE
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
    data TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS objects_kind ON objects (kind, anchor);
CREATE TABLE IF NOT EXISTS node (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN
        ('symptom', 'hypothesis', 'assumption', 'finding', 'evidence', 'gap')),
    status TEXT NOT NULL,
    label TEXT
);
CREATE TABLE IF NOT EXISTS edge (
    from_id TEXT NOT NULL,
    to_id TEXT NOT NULL,
    relation TEXT NOT NULL CHECK (relation IN
        ('supports', 'refutes', 'depends_on', 'explains', 'blocked_by')),
    PRIMARY KEY (from_id, to_id, relation)
);
CREATE TABLE IF NOT EXISTS dataset_refs (
    dataset TEXT NOT NULL,
    by TEXT NOT NULL,
    PRIMARY KEY (dataset, by)
);
CREATE TABLE IF NOT EXISTS external_refs (
    workspace TEXT NOT NULL,
    id TEXT NOT NULL,
    by TEXT NOT NULL,
    PRIMARY KEY (workspace, id, by)
);
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS recorded_sources (name TEXT PRIMARY KEY, spec TEXT NOT NULL);
";

/// `<data_dir>/workspaces/<wid>`.
pub fn dir(data_dir: &Path, wid: &str) -> PathBuf {
    data_dir.join("workspaces").join(wid)
}

/// `<data_dir>/workspaces/<wid>/workspace.db`.
pub fn path(data_dir: &Path, wid: &str) -> PathBuf {
    dir(data_dir, wid).join("workspace.db")
}

/// Create a workspace's directory and file with its schema (the first step of a create: the
/// registry row comes after). Idempotent; never touches an existing file's rows.
pub fn create(file: &Path) -> Result<()> {
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d.join("runs")).with_context(|| format!("create {}", d.display()))?;
    }
    let con = Connection::open(file).with_context(|| format!("create {}", file.display()))?;
    con.pragma_update(None, "journal_mode", "WAL")?;
    con.execute_batch(SCHEMA)?;
    con.execute_batch(EVENTS_DDL)?;
    con.execute_batch(DELIVERIES_DDL)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_is_idempotent_and_has_no_workspace_columns() {
        let dir = std::env::temp_dir().join(format!("tn-store-ws-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = path(&dir, "w_x");
        create(&file).unwrap();
        {
            let c = Connection::open(&file).unwrap();
            c.execute(
                "INSERT INTO panels (id, question, spec, dataset_ids, created_at_ms) VALUES ('p', 'q', '{}', '[]', 1)",
                [],
            )
            .unwrap();
        }
        create(&file).unwrap();
        let c = Connection::open(&file).unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM panels", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        let mut st = c
            .prepare("SELECT m.name, p.name FROM sqlite_master m, pragma_table_info(m.name) p WHERE m.type = 'table'")
            .unwrap();
        let cols: Vec<(String, String)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        // external_refs names the *other* workspace a citation points into
        let scoped: Vec<_> = cols
            .iter()
            .filter(|(t, c)| c == "workspace" && t != "external_refs")
            .collect();
        assert!(scoped.is_empty(), "{scoped:?}");
        assert!(dir.join("workspaces/w_x/runs").is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
