//! The `workspace.db` schema (port of `workspace/db.py`): workspace objects and the event log.
//!
//! The tables, columns and constraints are the Python daemon's, so its data dir carries over at
//! the switch (spec section 7.2, decision 3). A workspace.db an older Python daemon wrote is
//! migrated as `workspace/db.py: _setup` did (columns added since, the `code` event actor, the
//! pre-workspace w1 seed, hypothesis evidence lists to graph edges): a 0.1.x data dir opens too.
//! The catalog (`catalog.db`, ATTACHed as `catalog`) is the caller's (`open_attached`'s `catalog`
//! step; `tn_catalog::db`).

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
";

/// Columns added to tables an older workspace.db already holds (`_PANEL_COLUMNS`,
/// `_WORKSPACE_KIND_COLUMN`, `_WORKSPACE_COLUMN`), in the order Python adds them.
const ADDED_COLUMNS: [(&str, &str, &str); 6] = [
    (
        "panels",
        "answered_by",
        "ALTER TABLE panels ADD COLUMN answered_by TEXT",
    ),
    (
        "panels",
        "closed",
        "ALTER TABLE panels ADD COLUMN closed INTEGER NOT NULL DEFAULT 0",
    ),
    (
        "workspaces",
        "kind",
        "ALTER TABLE workspaces ADD COLUMN kind TEXT NOT NULL DEFAULT 'investigation' \
         CHECK (kind IN ('investigation', 'charts'))",
    ),
    (
        "panels",
        "workspace",
        "ALTER TABLE panels ADD COLUMN workspace TEXT NOT NULL DEFAULT 'w1'",
    ),
    (
        "objects",
        "workspace",
        "ALTER TABLE objects ADD COLUMN workspace TEXT NOT NULL DEFAULT 'w1'",
    ),
    (
        "events",
        "workspace",
        "ALTER TABLE events ADD COLUMN workspace TEXT NOT NULL DEFAULT 'w1'",
    ),
];

/// After the workspace columns exist.
const WORKSPACE_INDEXES: &str = "
CREATE INDEX IF NOT EXISTS panels_workspace ON panels (workspace);
CREATE INDEX IF NOT EXISTS objects_workspace ON objects (workspace, kind, anchor);
CREATE INDEX IF NOT EXISTS events_workspace ON events (workspace, seq);
";

fn columns(con: &Connection, table: &str) -> Result<Vec<String>> {
    let mut st = con.prepare(&format!("PRAGMA main.table_info({table})"))?;
    Ok(st
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<_>>()?)
}

/// `BEGIN IMMEDIATE`; `f`; COMMIT, or ROLLBACK on any error.
fn immediate(con: &Connection, f: impl FnOnce() -> Result<()>) -> Result<()> {
    con.execute_batch("BEGIN IMMEDIATE")?;
    match f() {
        Ok(()) => Ok(con.execute_batch("COMMIT")?),
        Err(e) => {
            let _ = con.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// `_migrate_event_actors`: an events table made before tier-2 runs rejects actor 'code';
/// SQLite cannot alter a CHECK, so the table is rebuilt, keeping every row and its seq.
fn migrate_event_actors(con: &Connection) -> Result<()> {
    let sql: String = con.query_row(
        "SELECT sql FROM main.sqlite_master WHERE type = 'table' AND name = 'events'",
        [],
        |r| r.get(0),
    )?;
    if sql.contains("'code'") {
        return Ok(());
    }
    immediate(con, || {
        con.execute_batch("ALTER TABLE events RENAME TO events_old")?;
        con.execute_batch(EVENTS_DDL)?;
        con.execute_batch(
            "INSERT INTO events (seq, ts_ms, actor, type, object_id, klass, payload) \
             SELECT seq, ts_ms, actor, type, object_id, klass, payload FROM events_old; \
             DROP TABLE events_old",
        )?;
        Ok(())
    })
}

/// `migrate_evidence_lists`: the `evidence_for` / `evidence_against` id lists of hypothesis
/// objects become `supports` / `refutes` edges from finding nodes, and the lists are emptied.
/// Idempotent: a hypothesis whose lists are empty is left alone.
fn migrate_evidence_lists(con: &Connection) -> Result<()> {
    let rows: Vec<(String, String, String)> = {
        let mut st = con.prepare(
            "SELECT id, workspace, data FROM objects WHERE kind = 'hypothesis' \
             AND json_array_length(data, '$.evidence_for') \
             + json_array_length(data, '$.evidence_against') > 0",
        )?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    if rows.is_empty() {
        return Ok(());
    }
    immediate(con, || {
        for (id, workspace, data) in &rows {
            con.execute(
                "INSERT OR IGNORE INTO node (workspace, id, kind, status) VALUES (?1, ?2, 'hypothesis', 'proposed')",
                [workspace, id],
            )?;
            for (field, relation) in [("evidence_for", "supports"), ("evidence_against", "refutes")] {
                let path = format!("$.{field}");
                con.execute(
                    "INSERT OR IGNORE INTO node (workspace, id, kind, status) \
                     SELECT ?1, value, 'finding', 'recorded' FROM json_each(?2, ?3)",
                    rusqlite::params![workspace, data, path],
                )?;
                con.execute(
                    "INSERT OR IGNORE INTO edge (workspace, from_id, to_id, relation) \
                     SELECT ?1, value, ?4, ?5 FROM json_each(?2, ?3)",
                    rusqlite::params![workspace, data, path, id, relation],
                )?;
            }
            con.execute(
                "UPDATE objects SET data = json_set(data, '$.evidence_for', json('[]'), \
                 '$.evidence_against', json('[]')) WHERE id = ?1",
                [id],
            )?;
        }
        Ok(())
    })
}

/// Bring an existing workspace.db to the current schema (`_setup` after its CREATEs).
fn migrate(con: &Connection) -> Result<()> {
    migrate_event_actors(con)?;
    for (table, column, ddl) in ADDED_COLUMNS {
        if !columns(con, table)?.iter().any(|c| c == column) {
            con.execute_batch(ddl)?;
        }
    }
    con.execute_batch(WORKSPACE_INDEXES)?;
    Ok(())
}

/// `_seed_w1`: workspace w1 exists from the start. Data from before workspaces becomes w1: its
/// creation time is the earliest event or panel (a fresh file: `now_ms`), its settings the old
/// `workspace_settings` rows. Ids continue at w2.
fn seed_w1(con: &Connection, now_ms: i64) -> Result<()> {
    immediate(con, || {
        let exists: bool = con.query_row("SELECT EXISTS (SELECT 1 FROM workspaces LIMIT 1)", [], |r| r.get(0))?;
        if !exists {
            let earliest: Option<i64> = con.query_row(
                "SELECT MIN(t) FROM (SELECT MIN(ts_ms) AS t FROM events \
                 UNION ALL SELECT MIN(created_at_ms) FROM panels)",
                [],
                |r| r.get(0),
            )?;
            let settings: String = con.query_row(
                "SELECT COALESCE(json_group_object(key, value), '{}') FROM workspace_settings",
                [],
                |r| r.get(0),
            )?;
            con.execute(
                "INSERT INTO workspaces (id, title, created_at_ms, opened_at_ms, settings) \
                 VALUES ('w1', 'Workspace 1', ?1, ?2, ?3)",
                rusqlite::params![earliest.unwrap_or(now_ms), now_ms, settings],
            )?;
        }
        con.execute(
            "INSERT INTO counters VALUES ('w', 1) ON CONFLICT DO UPDATE SET n = MAX(n, 1)",
            [],
        )?;
        Ok(())
    })
}

/// Open (creating) `workspace.db` at `path`; `now_ms` stamps a fresh w1.
pub fn open(path: &Path, now_ms: i64) -> Result<Arc<SqliteDb>> {
    open_attached(path, &[], now_ms, |_| Ok(()))
}

/// `open`, with `attach` (schema name, file) ATTACHed to every connection and `catalog` run
/// once before the workspace schema, as Python's `_setup` orders it (the catalog creates its
/// tables in its schema and moves those an old workspace.db still holds there).
pub fn open_attached(
    path: &Path,
    attach: &[(&str, std::path::PathBuf)],
    now_ms: i64,
    catalog: impl FnOnce(&Connection) -> Result<()>,
) -> Result<Arc<SqliteDb>> {
    SqliteDb::open(path, attach, |con| {
        // every setup step is idempotent; NORMAL never corrupts a WAL database
        con.pragma_update(None, "synchronous", "NORMAL")?;
        let r = (|| {
            catalog(con)?;
            con.execute_batch(SCHEMA)?;
            con.execute_batch(EVENTS_DDL)?;
            migrate(con)?;
            seed_w1(con, now_ms)?;
            migrate_evidence_lists(con)
        })();
        con.pragma_update(None, "synchronous", "FULL")?;
        r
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

    /// A workspace.db from before workspaces, tier-2 runs, panel closing and graph edges (the
    /// Python daemon's oldest shape) opens, migrated as `workspace/db.py: _setup` migrated it.
    #[test]
    fn migrates_an_old_python_workspace_db() {
        let dir = std::env::temp_dir().join(format!("tn-store-ws-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("workspace.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE panels (id TEXT PRIMARY KEY, question TEXT NOT NULL, status TEXT NOT NULL \
                 DEFAULT 'open', spec TEXT NOT NULL, dataset_ids TEXT NOT NULL, created_at_ms INTEGER NOT NULL);
                 CREATE TABLE objects (id TEXT PRIMARY KEY, kind TEXT NOT NULL, anchor TEXT, deleted INTEGER \
                 NOT NULL DEFAULT 0, created_at_ms INTEGER NOT NULL, data TEXT NOT NULL);
                 CREATE TABLE events (seq INTEGER PRIMARY KEY AUTOINCREMENT, ts_ms INTEGER NOT NULL, \
                 actor TEXT NOT NULL CHECK (actor IN ('claude', 'user', 'system')), type TEXT NOT NULL, \
                 object_id TEXT, klass TEXT NOT NULL CHECK (klass IN ('intentional', 'ambient', 'internal')), \
                 payload TEXT NOT NULL);
                 CREATE TABLE workspace_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO workspace_settings VALUES ('range', '1h');
                 INSERT INTO panels VALUES ('p1', 'why?', 'open', '{}', '[]', 30);
                 INSERT INTO events (seq, ts_ms, actor, type, klass, payload) VALUES (7, 50, 'user', 'x', 'ambient', '{}');
                 INSERT INTO objects VALUES ('h1', 'hypothesis', NULL, 0, 40,
                   '{\"text\": \"t\", \"evidence_for\": [\"f1\"], \"evidence_against\": [\"f2\", \"f3\"]}');",
            )
            .unwrap();
        }
        let db = open(&path, 100).unwrap();
        db.with(|c| {
            for (t, col) in [("panels", "closed"), ("panels", "answered_by"), ("panels", "workspace")] {
                assert!(columns(c, t)?.iter().any(|x| x == col), "{t}.{col}");
            }
            assert!(columns(c, "objects")?.iter().any(|x| x == "workspace"));
            assert!(columns(c, "events")?.iter().any(|x| x == "workspace"));
            // the event kept its seq, and a code event is accepted now
            let seq: i64 = c.query_row("SELECT seq FROM events WHERE type = 'x'", [], |r| r.get(0))?;
            assert_eq!(seq, 7);
            c.execute(
                "INSERT INTO events (ts_ms, actor, type, klass, payload) VALUES (60, 'code', 'y', 'internal', '{}')",
                [],
            )?;
            // w1: created at the earliest panel or event, settings from workspace_settings
            let w1: (i64, i64, String, String) = c.query_row(
                "SELECT created_at_ms, opened_at_ms, settings, kind FROM workspaces WHERE id = 'w1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            assert_eq!(w1, (30, 100, r#"{"range":"1h"}"#.into(), "investigation".into()));
            let mut st = c.prepare("SELECT from_id, to_id, relation FROM edge ORDER BY from_id")?;
            let edges: Vec<(String, String, String)> = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let e = |f: &str, r: &str| (f.to_string(), "h1".to_string(), r.to_string());
            assert_eq!(edges, vec![e("f1", "supports"), e("f2", "refutes"), e("f3", "refutes")]);
            let nodes: i64 = c.query_row("SELECT COUNT(*) FROM node WHERE workspace = 'w1'", [], |r| r.get(0))?;
            assert_eq!(nodes, 4);
            let data: String = c.query_row("SELECT data FROM objects WHERE id = 'h1'", [], |r| r.get(0))?;
            let lists: (i64, i64, String) = c.query_row(
                "SELECT json_array_length(?1, '$.evidence_for'), json_array_length(?1, '$.evidence_against'), \
                 json_extract(?1, '$.text')",
                [&data],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(lists, (0, 0, "t".into()));
            anyhow::Ok(())
        })
        .unwrap();
        drop(db);
        // and again: every step is idempotent
        let again = open(&path, 200).unwrap();
        let (edges, opened): (i64, i64) = again
            .with(|c| {
                anyhow::Ok(c.query_row(
                    "SELECT (SELECT COUNT(*) FROM edge), (SELECT opened_at_ms FROM workspaces WHERE id = 'w1')",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap();
        assert_eq!((edges, opened), (3, 100));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
