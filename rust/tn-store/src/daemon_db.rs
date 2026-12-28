//! `daemon.db`: what spans workspaces (design-docs/workspace-scoping.md section 7). The workspace
//! registry, agent bindings, sources, lessons, catalog proposals and pointers, label listings,
//! operating profiles and the global event log. `catalog.db` is ATTACHed to every connection as
//! `catalog` (the caller's `catalog` setup step; `tn_catalog::db`).
//!
//! A workspace's own rows live in its own file (`workspace_db`); nothing here has a row per panel
//! or object. Global objects that came from a workspace (lessons, proposals) keep the id of the
//! workspace they came from as data (`workspace`), they are not scoped by it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use rusqlite::Connection;

use crate::SqliteDb;

/// The registry's states: `open` (writable), `closed` (read-only, hidden by default), `deleting`
/// (refused everywhere; startup resumes the delete).
pub const STATES: [&str; 3] = ["open", "closed", "deleting"];

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS workspaces (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL CHECK (length(trim(title)) > 0),
    question TEXT,
    kind TEXT NOT NULL DEFAULT 'investigation' CHECK (kind IN ('investigation', 'charts')),
    state TEXT NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'closed', 'deleting')),
    created_at_ms INTEGER NOT NULL,
    last_used_ms INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS workspaces_one_charts ON workspaces (kind) WHERE kind = 'charts';
CREATE TABLE IF NOT EXISTS bindings (
    agent TEXT PRIMARY KEY,
    workspace TEXT NOT NULL,
    bound_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sources (
    name TEXT PRIMARY KEY,
    spec TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS lessons (
    id TEXT PRIMARY KEY,
    workspace TEXT NOT NULL,
    data TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS catalog_proposals (
    id TEXT PRIMARY KEY,
    workspace TEXT NOT NULL,
    data TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS catalog_binding_gaps (
    level TEXT NOT NULL,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    role TEXT NOT NULL,
    gap_id TEXT NOT NULL,
    PRIMARY KEY (level, source, kind, key, role)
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
";

/// Open (creating) `daemon.db` at `path`, with `attach` (schema name, file) ATTACHed to every
/// connection; `setup` runs once first (the catalog's schema), then the global schema and the
/// global event log.
pub fn open(
    path: &Path,
    attach: &[(&str, PathBuf)],
    setup: impl FnOnce(&Connection) -> Result<()>,
) -> Result<Arc<SqliteDb>> {
    SqliteDb::open(path, attach, |con| {
        // every setup step is idempotent; NORMAL never corrupts a WAL database
        con.pragma_update(None, "synchronous", "NORMAL")?;
        let r = (|| {
            setup(con)?;
            con.execute_batch(SCHEMA)?;
            con.execute_batch(crate::workspace_db::EVENTS_DDL)?;
            Ok(())
        })();
        con.pragma_update(None, "synchronous", "FULL")?;
        r
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_twice_and_holds_one_charts_workspace() {
        let dir = std::env::temp_dir().join(format!("tn-store-daemon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = open(&dir.join("daemon.db"), &[], |_| Ok(())).unwrap();
        db.with(|c| {
            c.execute(
                "INSERT INTO workspaces (id, title, kind, created_at_ms, last_used_ms) VALUES ('w_a', 'Charts', 'charts', 1, 1)",
                [],
            )?;
            let again = c.execute(
                "INSERT INTO workspaces (id, title, kind, created_at_ms, last_used_ms) VALUES ('w_b', 'Charts', 'charts', 1, 1)",
                [],
            );
            assert!(again.is_err(), "a second Charts workspace");
            let bad = c.execute(
                "INSERT INTO workspaces (id, title, state, created_at_ms, last_used_ms) VALUES ('w_c', 'x', 'archived', 1, 1)",
                [],
            );
            assert!(bad.is_err(), "an unknown state");
            anyhow::Ok(())
        })
        .unwrap();
        drop(db);
        let again = open(&dir.join("daemon.db"), &[], |_| Ok(())).unwrap();
        let n: i64 = again
            .with(|c| anyhow::Ok(c.query_row("SELECT COUNT(*) FROM workspaces", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(n, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
