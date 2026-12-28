//! Immutable datasets in DuckDB (`series.duckdb`; port of the parts of `datasets/store.py` the
//! P3 slice uses): metadata, lineage, delete. Every call runs on the calling thread's own DuckDB
//! connection (tn-store).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::app::App;
use crate::error::{AppError, Result};
use crate::uncertainty::StatKey;

pub use crate::duck_schema::SCHEMA;

/// Create or migrate the schema, in one transaction.
pub fn setup(con: &duckdb::Connection) -> anyhow::Result<()> {
    con.execute_batch("BEGIN")?;
    for s in SCHEMA {
        if let Err(e) = con.execute_batch(s) {
            let _ = con.execute_batch("ROLLBACK");
            return Err(e.into());
        }
    }
    con.execute_batch("COMMIT")?;
    Ok(())
}

/// `(table, column, type)` of every column the schema makes.
fn schema_columns(con: &duckdb::Connection) -> anyhow::Result<std::collections::BTreeSet<(String, String, String)>> {
    let mut st = con.prepare(
        "SELECT table_name, column_name, data_type FROM information_schema.columns WHERE table_schema = 'main'",
    )?;
    let rows = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<duckdb::Result<_>>()?;
    Ok(rows)
}

/// Can the daemon use the series.duckdb at `path`: this DuckDB reads it, the schema migrates,
/// and every column the schema makes is there with its type afterwards. The probe connection is
/// this thread's and closed on return.
fn probe_series(path: &std::path::Path) -> anyhow::Result<()> {
    let want = {
        let mem = tn_store::duck::open_in_memory()?;
        setup(&mem)?;
        schema_columns(&mem)?
    };
    let con = tn_store::duck::open_connection(path)?;
    setup(&con)?;
    let have = schema_columns(&con)?;
    let missing: Vec<String> = want
        .difference(&have)
        .map(|(t, c, ty)| format!("{t}.{c} {ty}"))
        .collect();
    if !missing.is_empty() {
        anyhow::bail!("schema does not match (no {})", missing.join(", "));
    }
    Ok(())
}

/// A free `series.duckdb.pre-0.3[.<n>]` beside `path`.
fn aside_path(path: &std::path::Path) -> std::path::PathBuf {
    (1..)
        .map(|n| match n {
            1 => path.with_file_name("series.duckdb.pre-0.3"),
            n => path.with_file_name(format!("series.duckdb.pre-0.3.{n}")),
        })
        .find(|p| !p.exists())
        .expect("a free name")
}

/// Open the data dir's `series.duckdb` (spec 2026-12-24 section 7.2, decision 3): a file an
/// older daemon wrote is used as is when this DuckDB reads it and its schema migrates; otherwise
/// it (and its WAL) is renamed `series.duckdb.pre-0.3`, logged once, and an empty cache starts
/// (panels show missing data until their queries run again). A file another process holds open
/// is an error, never set aside.
pub fn open_series(data_dir: &std::path::Path) -> anyhow::Result<std::sync::Arc<tn_store::DuckDb>> {
    let path = data_dir.join("series.duckdb");
    if path.exists()
        && let Err(e) = probe_series(&path)
    {
        let why = format!("{e:#}");
        if why.to_lowercase().contains("lock") {
            return Err(e.context(format!("cannot open {}", path.display())));
        }
        let aside = aside_path(&path);
        std::fs::rename(&path, &aside)
            .map_err(|r| anyhow::anyhow!("cannot set {} aside ({why}): {r}", path.display()))?;
        let wal = path.with_file_name("series.duckdb.wal");
        if wal.exists() {
            let mut aside_wal = aside.clone().into_os_string();
            aside_wal.push(".wal");
            std::fs::rename(&wal, &aside_wal)?;
        }
        tracing::warn!(
            "series.duckdb cannot be used ({why}): moved to {}; starting an empty series cache \
             (panels show missing data until their queries run again)",
            aside.display()
        );
    }
    tn_store::DuckDb::open(&path, setup)
}

fn table_id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Every dataset id -> its parents.
pub fn lineage(app: &App) -> Result<HashMap<String, Vec<String>>> {
    app.duck.with(|con| {
        let mut st = con.prepare("SELECT id, meta FROM datasets")?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<duckdb::Result<Vec<_>>>()?;
        Ok::<_, AppError>(
            rows.into_iter()
                .map(|(id, meta)| {
                    let parents = serde_json::from_str::<Value>(&meta)
                        .ok()
                        .and_then(|m| m.get("parents").and_then(Value::as_array).cloned())
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|p| p.as_str().map(String::from))
                        .collect();
                    (id, parents)
                })
                .collect(),
        )
    })
}

/// The dataset GC (design section 7): delete every dataset that no workspace references
/// (`dataset_refs` of every open or closed workspace), no lesson or proposal names, no kept one
/// derives from, and no call in flight pins. The pins are checked, and the delete done, with the
/// pin table locked, so a call cannot pin a dataset between the check and the delete. Returns
/// the deleted ids. A workspace whose file cannot be read stops the GC (nothing is deleted).
pub fn gc(app: &App) -> Result<Vec<String>> {
    let lineage = lineage(app)?;
    let mut keep: HashSet<String> = HashSet::new();
    for r in app.global(crate::workspaces::all)? {
        keep.extend(app.ws(&r.id, crate::refs::referenced)?);
    }
    app.global(|con| {
        for table in ["lessons", "catalog_proposals"] {
            let mut st = con.prepare(&format!("SELECT data FROM {table}"))?;
            let rows: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            for data in rows {
                if let Ok(v) = serde_json::from_str::<Value>(&data) {
                    keep.extend(crate::refs::datasets_in(&v).into_iter().map(String::from));
                }
            }
        }
        Ok(())
    })?;
    let pins = app.pins.clone();
    pins.locked(|held| {
        keep.extend(held.keys().cloned());
        // what a kept dataset derives from stays too
        let mut todo: Vec<String> = keep.iter().cloned().collect();
        while let Some(d) = todo.pop() {
            for p in lineage.get(&d).into_iter().flatten() {
                if keep.insert(p.clone()) {
                    todo.push(p.clone());
                }
            }
        }
        let mut gone: Vec<String> = lineage.keys().filter(|d| !keep.contains(*d)).cloned().collect();
        gone.sort();
        delete_many(app, &gone)?;
        Ok(gone)
    })
}

/// What a dataset id stands for never changes: its meta and rows are inserted in one
/// transaction, never updated, and a deleted id is never handed out again (ids count up). So a
/// committed read of them can be kept until the dataset is deleted. One analyze reads the same
/// few metas a dozen times, and each DuckDB statement costs about a millisecond (69ix.53).
#[derive(Default)]
pub struct DatasetCache {
    inner: Mutex<CacheInner>,
}

#[derive(Default)]
struct CacheInner {
    /// bumped by every delete: a read that began before it is not kept
    generation: u64,
    metas: HashMap<String, Arc<Value>>,
    /// the `__name__`s among a dataset's series labels
    names: HashMap<String, Arc<Vec<String>>>,
    /// op_statistics keys this process stored, by dataset (deleted with it)
    stats: HashMap<String, HashSet<StatKey>>,
}

impl DatasetCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, CacheInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn generation(&self) -> u64 {
        self.lock().generation
    }

    /// Drop `ids` and start a new generation (a delete calls it before and after its commit).
    pub fn forget(&self, ids: &[String]) {
        let mut c = self.lock();
        c.generation += 1;
        for id in ids {
            c.metas.remove(id);
            c.names.remove(id);
            c.stats.remove(id);
        }
    }

    /// The generation a statistics insert starts in (pass it to [`Self::stats_recorded`]).
    pub(crate) fn stat_generation(&self) -> u64 {
        self.generation()
    }

    /// Whether this process stored statistic `key` (and its dataset was not deleted since).
    pub(crate) fn stat_recorded(&self, key: &StatKey) -> bool {
        self.lock().stats.get(&key.0).is_some_and(|s| s.contains(key))
    }

    /// `keys` are stored (committed), by an insert that started in `generation`.
    pub(crate) fn stats_recorded(&self, generation: u64, keys: Vec<StatKey>) {
        let mut c = self.lock();
        if c.generation != generation {
            return;
        }
        for k in keys {
            c.stats.entry(k.0.clone()).or_default().insert(k);
        }
    }

    /// The cached series names of dataset `id`, or `read()` kept when nothing was deleted
    /// meanwhile and the read saw only committed data (`committed`).
    pub fn names(&self, id: &str, read: impl FnOnce() -> Result<(Vec<String>, bool)>) -> Result<Arc<Vec<String>>> {
        if let Some(n) = self.lock().names.get(id) {
            return Ok(n.clone());
        }
        let generation = self.generation();
        let (names, committed) = read()?;
        let names = Arc::new(names);
        let mut c = self.lock();
        if committed && c.generation == generation {
            c.names.insert(id.to_string(), names.clone());
        }
        Ok(names)
    }
}

/// Dataset `id`'s meta; pins it for the current call (the GC skips it until the call ends).
pub fn meta(app: &App, id: &str) -> Result<Value> {
    app.pin(id);
    let cache = &app.datasets;
    if let Some(m) = cache.lock().metas.get(id) {
        return Ok((**m).clone());
    }
    let generation = cache.generation();
    let (meta, committed) = app.duck.with(|con| {
        let mut st = con.prepare_cached("SELECT meta FROM datasets WHERE id = ?")?;
        let mut rows = st.query([id])?;
        match rows.next()? {
            Some(r) => Ok((
                serde_json::from_str::<Value>(&r.get::<_, String>(0)?)?,
                !app.duck.in_transaction(),
            )),
            None => Err(AppError::not_found(format!("dataset {id} not found"))),
        }
    })?;
    let mut c = cache.lock();
    // inside a transaction the row may be this thread's own uncommitted insert
    if committed && c.generation == generation {
        c.metas.insert(id.to_string(), Arc::new(meta.clone()));
    }
    Ok(meta)
}

/// Remove `ids` and their rows, values and statistics in one transaction; returns how many
/// datasets were removed (an id already gone is skipped).
pub fn delete_many(app: &App, ids: &[String]) -> Result<i64> {
    let mut ids: Vec<String> = ids.to_vec();
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return Ok(0);
    }
    app.compute.forget(&ids);
    app.datasets.forget(&ids);
    let n = app.duck.transaction(|con| {
        let list = format!(
            "[{}]",
            ids.iter()
                .map(|i| format!("'{}'", i.replace('\'', "''")))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let n: i64 = con.query_row(
            &format!("SELECT count(*) FROM datasets WHERE list_contains({list}, id)"),
            [],
            |r| r.get(0),
        )?;
        for id in &ids {
            if table_id_ok(id) {
                con.execute_batch(&format!("DROP TABLE IF EXISTS \"tbl_{id}\""))?;
            }
        }
        for (table, column) in [
            ("dataset_rows", "dataset_id"),
            ("dist_rows", "dataset_id"),
            ("dist_columns", "dataset_id"),
            ("sample_values", "dataset_id"),
            ("op_statistics", "dataset"),
            ("datasets", "id"),
        ] {
            con.execute_batch(&format!("DELETE FROM {table} WHERE list_contains({list}, {column})"))?;
        }
        Ok(n)
    });
    // a read that began before the commit may have kept what it saw
    app.datasets.forget(&ids);
    n
}
