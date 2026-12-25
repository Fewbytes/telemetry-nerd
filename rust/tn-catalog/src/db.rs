//! `catalog.db`: the learned catalog in its own SQLite file (port of `catalog/db.py`). The
//! tables, columns, `user_version` and the JSON text of every value are the Python daemon's, so
//! a file one daemon wrote opens in the other.
//!
//! The workspace connection ATTACHes the file as schema `catalog` (one transaction spans a store
//! write and its event); [`open_catalog_db`] opens it on its own.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, bail};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use tn_store::SqliteDb;

use crate::name_facts::facts_from_name;
use crate::pyx::{dumps, dumps_sorted};
use crate::rules::facts_from_claims;

pub const CATALOG_SCHEMA_VERSION: i64 = 1;

/// catalog tables, in the order they are created and migrated
pub const CATALOG_TABLES: [&str; 7] = [
    "catalog_metrics",
    "catalog_families",
    "catalog_family_rejections",
    "catalog_claims",
    "catalog_relations",
    "catalog_bindings",
    "catalog_samples",
];

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS {s}.catalog_metrics (
    source TEXT NOT NULL,
    metric TEXT NOT NULL,
    first_seen_ms INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL,
    present INTEGER NOT NULL DEFAULT 1,
    family TEXT,
    dimension TEXT,
    is_family INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (source, metric)
);
CREATE TABLE IF NOT EXISTS {s}.catalog_families (
    source TEXT NOT NULL,
    template TEXT NOT NULL,
    members INTEGER NOT NULL,
    distinct_dims INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'detected',
    decided_by TEXT,
    basis TEXT,
    ts_ms INTEGER NOT NULL,
    PRIMARY KEY (source, template)
);
CREATE TABLE IF NOT EXISTS {s}.catalog_family_rejections (
    source TEXT NOT NULL,
    template TEXT NOT NULL,
    decided_by TEXT NOT NULL,
    ts_ms INTEGER NOT NULL,
    PRIMARY KEY (source, template)
);
CREATE TABLE IF NOT EXISTS {s}.catalog_claims (
    source TEXT NOT NULL,
    metric TEXT NOT NULL,
    field TEXT NOT NULL,
    origin TEXT NOT NULL,
    value TEXT NOT NULL,
    confidence REAL NOT NULL,
    verified_by TEXT,
    citation TEXT,
    ts_ms INTEGER NOT NULL,
    PRIMARY KEY (source, metric, field, origin)
);
CREATE TABLE IF NOT EXISTS {s}.catalog_relations (
    level TEXT NOT NULL,
    source TEXT NOT NULL,
    subject TEXT NOT NULL,
    kind TEXT NOT NULL,
    object TEXT NOT NULL,
    origin TEXT NOT NULL,
    confidence REAL NOT NULL,
    retracted INTEGER NOT NULL DEFAULT 0,
    params TEXT NOT NULL,
    basis TEXT,
    ts_ms INTEGER NOT NULL,
    PRIMARY KEY (level, source, subject, kind, object, origin)
);
CREATE TABLE IF NOT EXISTS {s}.catalog_bindings (
    level TEXT NOT NULL,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    origin TEXT NOT NULL,
    confidence REAL NOT NULL,
    retracted INTEGER NOT NULL DEFAULT 0,
    roles TEXT NOT NULL,
    join_on TEXT NOT NULL,
    basis TEXT,
    ts_ms INTEGER NOT NULL,
    PRIMARY KEY (level, source, kind, key, origin)
);
CREATE TABLE IF NOT EXISTS {s}.catalog_samples (
    source TEXT NOT NULL,
    metric TEXT NOT NULL,
    window_ms INTEGER NOT NULL,
    step_ms INTEGER NOT NULL,
    series INTEGER NOT NULL,
    voting INTEGER NOT NULL,
    n INTEGER NOT NULL,
    min REAL,
    max REAL,
    negatives INTEGER NOT NULL,
    increases INTEGER NOT NULL,
    decreases INTEGER NOT NULL,
    resets INTEGER NOT NULL,
    small_decreases INTEGER NOT NULL,
    gauge_voters INTEGER NOT NULL,
    integral INTEGER NOT NULL,
    constant INTEGER NOT NULL,
    verdict TEXT NOT NULL,
    dataset TEXT NOT NULL,
    scanned_ms INTEGER NOT NULL,
    PRIMARY KEY (source, metric)
);
";

const MEMBERS: [&str; 3] = ["_bucket", "_sum", "_count"];

/// columns catalog_metrics gained after it was first created (metric-name families)
const METRIC_COLUMNS: [(&str, &str); 3] = [
    ("family", "ALTER TABLE {s}.catalog_metrics ADD COLUMN family TEXT"),
    ("dimension", "ALTER TABLE {s}.catalog_metrics ADD COLUMN dimension TEXT"),
    (
        "is_family",
        "ALTER TABLE {s}.catalog_metrics ADD COLUMN is_family INTEGER NOT NULL DEFAULT 0",
    ),
];

/// Create the catalog tables in `schema`, or add what an older file lacks (idempotent).
pub fn create_schema(con: &Connection, schema: &str) -> Result<()> {
    con.execute_batch(&SCHEMA.replace("{s}", schema))?;
    let have: BTreeSet<String> = {
        let mut st = con.prepare(&format!("PRAGMA {schema}.table_info(catalog_metrics)"))?;
        st.query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (column, ddl) in METRIC_COLUMNS {
        if !have.contains(column) {
            con.execute_batch(&ddl.replace("{s}", schema))?;
        }
    }
    con.execute_batch(&format!(
        "CREATE INDEX IF NOT EXISTS {schema}.catalog_metrics_family ON catalog_metrics (source, family)"
    ))?;
    Ok(())
}

/// `_move_catalog`: the catalog tables of a workspace.db made before catalog.db (t2e5.3, Python
/// 0.1.x) move into the attached catalog `schema` (created first): their rows are copied (a row
/// the catalog already holds wins) and the old tables are dropped, in one transaction. True if
/// anything moved (the caller then reruns `upgrade` with `force`).
pub fn move_legacy(con: &Connection, schema: &str) -> Result<bool> {
    let mut legacy = Vec::new();
    for t in CATALOG_TABLES {
        let found: bool = con.query_row(
            "SELECT EXISTS (SELECT 1 FROM main.sqlite_master WHERE type = 'table' AND name = ?1)",
            [t],
            |r| r.get(0),
        )?;
        if found {
            legacy.push(t);
        }
    }
    if legacy.is_empty() {
        return Ok(false);
    }
    let cols = |db: &str, t: &str| -> Result<Vec<String>> {
        let mut st = con.prepare(&format!("PRAGMA {db}.table_info({t})"))?;
        Ok(st
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<_>>()?)
    };
    con.execute_batch("BEGIN IMMEDIATE")?;
    let r = (|| -> Result<()> {
        for t in &legacy {
            let old: BTreeSet<String> = cols("main", t)?.into_iter().collect();
            let shared: Vec<String> = cols(schema, t)?.into_iter().filter(|c| old.contains(c)).collect();
            let list = shared.join(", ");
            con.execute_batch(&format!(
                "INSERT OR IGNORE INTO {schema}.{t} ({list}) SELECT {list} FROM main.{t}; DROP TABLE main.{t}"
            ))?;
        }
        Ok(())
    })();
    match r {
        Ok(()) => {
            con.execute_batch("COMMIT")?;
            Ok(true)
        }
        Err(e) => {
            let _ = con.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

pub fn schema_version(con: &Connection, schema: &str) -> Result<i64> {
    Ok(con.query_row(&format!("PRAGMA {schema}.user_version"), [], |r| r.get(0))?)
}

/// Normalise a catalog older than CATALOG_SCHEMA_VERSION and stamp the version. `force` reruns
/// every step (each is idempotent).
pub fn upgrade(con: &Connection, schema: &str, force: bool) -> Result<()> {
    let version = schema_version(con, schema)?;
    if version > CATALOG_SCHEMA_VERSION {
        bail!(
            "catalog schema version {version} is newer than this telemetry-nerd supports \
             ({CATALOG_SCHEMA_VERSION}); upgrade telemetry-nerd"
        );
    }
    if version == CATALOG_SCHEMA_VERSION && !force {
        return Ok(());
    }
    con.execute_batch("BEGIN IMMEDIATE")?;
    let r = (|| -> Result<()> {
        if version < 1 || force {
            histogram_bases(con, schema)?;
        }
        con.execute_batch(&format!("PRAGMA {schema}.user_version = {CATALOG_SCHEMA_VERSION}"))?;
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

type Have = BTreeSet<(String, String)>;

/// v1 (or56): catalogue the base X of every classic histogram whose X_bucket and X_count are
/// catalogued, and point accepted bindings at X instead of X_bucket.
fn histogram_bases(con: &Connection, s: &str) -> Result<()> {
    let mut have: Have = {
        let mut st = con.prepare(&format!("SELECT source, metric FROM {s}.catalog_metrics"))?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (src, metric) in have.clone() {
        if let Some(base) = metric.strip_suffix("_bucket")
            && have.contains(&(src.clone(), format!("{base}_count")))
        {
            add_base(con, s, &src, base, &mut have)?;
        }
    }
    let rows: Vec<(String, String, String, String, String, String)> = {
        let mut st = con.prepare(&format!(
            "SELECT level, source, kind, key, origin, roles FROM {s}.catalog_bindings WHERE level = 'catalog'"
        ))?;
        st.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    for (level, src, kind, key, origin, roles_json) in rows {
        let roles: serde_json::Map<String, Value> = serde_json::from_str(&roles_json)?;
        let mut fixed = serde_json::Map::new();
        for (r, m) in &roles {
            let name = histogram_name(con, s, &src, m.as_str(), &have)?;
            fixed.insert(r.clone(), name.map_or(Value::Null, Value::String));
        }
        if fixed == roles {
            continue;
        }
        for (r, m) in &fixed {
            if m != &roles[r]
                && let Some(m) = m.as_str()
            {
                add_base(con, s, &src, m, &mut have)?;
            }
        }
        con.execute(
            &format!(
                "UPDATE {s}.catalog_bindings SET roles = ? \
                 WHERE level = ? AND source = ? AND kind = ? AND key = ? AND origin = ?"
            ),
            params![dumps_sorted(&Value::Object(fixed)), level, src, kind, key, origin],
        )?;
    }
    Ok(())
}

/// The entry and rule claims learn gives a classic histogram base X, seen when its members
/// were. Nothing if X is already catalogued.
fn add_base(con: &Connection, s: &str, source: &str, base: &str, have: &mut Have) -> Result<()> {
    if have.contains(&(source.to_string(), base.to_string())) {
        return Ok(());
    }
    let members: Vec<String> = MEMBERS.iter().map(|m| format!("{base}{m}")).collect();
    let (first, last, present): (Option<i64>, Option<i64>, Option<i64>) = con.query_row(
        &format!(
            "SELECT MIN(first_seen_ms), MAX(last_seen_ms), MAX(present) FROM {s}.catalog_metrics \
             WHERE source = ? AND metric IN (?, ?, ?)"
        ),
        params![source, members[0], members[1], members[2]],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    con.execute(
        &format!(
            "INSERT INTO {s}.catalog_metrics (source, metric, first_seen_ms, last_seen_ms, present) \
             VALUES (?, ?, ?, ?, ?)"
        ),
        params![source, base, first, last, present],
    )?;
    let sql = format!(
        "INSERT OR IGNORE INTO {s}.catalog_claims (source, metric, field, origin, value, \
         confidence, citation, ts_ms) VALUES (?, ?, ?, 'rule', ?, ?, ?, ?)"
    );
    con.execute(
        &sql,
        params![
            source,
            base,
            "type",
            dumps(&json!("histogram")),
            0.9,
            "classic histogram base: _bucket/_sum/_count",
            last
        ],
    )?;
    con.execute(
        &sql,
        params![
            source,
            base,
            "histogram_family",
            dumps(&json!(members)),
            0.95,
            "classic histogram: _bucket/_sum/_count series",
            last
        ],
    )?;
    have.insert((source.to_string(), base.to_string()));
    Ok(())
}

/// X for a role bound to X_bucket of a classic histogram (X_count is catalogued, or X_bucket's
/// type is histogram or unknown).
fn histogram_name(
    con: &Connection,
    s: &str,
    source: &str,
    metric: Option<&str>,
    have: &Have,
) -> Result<Option<String>> {
    let Some(metric) = metric.filter(|m| !m.is_empty()) else {
        return Ok(metric.map(String::from));
    };
    let Some(base) = metric.strip_suffix("_bucket") else {
        return Ok(Some(metric.into()));
    };
    if !have.contains(&(source.to_string(), metric.to_string())) {
        return Ok(Some(metric.into()));
    }
    if have.contains(&(source.to_string(), format!("{base}_count"))) {
        return Ok(Some(base.into()));
    }
    let claims = crate::store::claims_rows(con, &format!("{s}.catalog_claims"), source, metric)?;
    let facts = if claims.is_empty() {
        facts_from_name(metric)
    } else {
        facts_from_claims(&claims)
    };
    Ok(Some(if matches!(facts.r#type.as_deref(), Some("histogram") | None) {
        base.into()
    } else {
        metric.into()
    }))
}

pub fn setup(con: &Connection, schema: &str) -> Result<()> {
    create_schema(con, schema)?;
    upgrade(con, schema, false)
}

/// A catalog.db on its own (one connection per thread), created or normalised to the current
/// schema version.
pub fn open_catalog_db(path: &Path) -> Result<Arc<SqliteDb>> {
    SqliteDb::open(path, &[], |con| setup(con, "main"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_catalog_tables_out_of_an_old_workspace_db() {
        let con = Connection::open_in_memory().unwrap();
        con.execute_batch(
            "ATTACH ':memory:' AS catalog;
             CREATE TABLE main.catalog_metrics (source TEXT NOT NULL, metric TEXT NOT NULL,
               first_seen_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL, PRIMARY KEY (source, metric));
             INSERT INTO main.catalog_metrics VALUES ('vm', 'up', 1, 2), ('vm', 'dup', 1, 2);",
        )
        .unwrap();
        create_schema(&con, "catalog").unwrap();
        con.execute_batch(
            "INSERT INTO catalog.catalog_metrics (source, metric, first_seen_ms, last_seen_ms) VALUES ('vm', 'dup', 9, 9)",
        )
        .unwrap();
        assert!(move_legacy(&con, "catalog").unwrap());
        let rows: Vec<(String, i64, i64)> = con
            .prepare("SELECT metric, first_seen_ms, present FROM catalog.catalog_metrics ORDER BY metric")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        // a row the catalog already holds wins; columns the old table lacks take their defaults
        assert_eq!(rows, vec![("dup".into(), 9, 1), ("up".into(), 1, 1)]);
        let left: i64 = con
            .query_row(
                "SELECT COUNT(*) FROM main.sqlite_master WHERE name = 'catalog_metrics'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);
        assert!(!move_legacy(&con, "catalog").unwrap());
    }
}
