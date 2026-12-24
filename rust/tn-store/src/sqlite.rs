//! A SQLite database opened once per thread (port of `telemetry_nerd/sqlite_db.py`).
//!
//! Every thread gets its own `rusqlite::Connection` (WAL, `busy_timeout`), so a statement from
//! one thread can never land inside another thread's `BEGIN IMMEDIATE`. SQLite's own file locking
//! serialises writers: WAL lets readers run beside one writer, and `busy_timeout` makes a second
//! writer wait instead of failing with "database is locked".

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use anyhow::{Context, Result, bail};
use rusqlite::Connection;

pub const BUSY_TIMEOUT_MS: u64 = 30_000;

struct Held {
    con: Connection,
    owner: std::thread::ThreadId,
    open: Arc<AtomicUsize>,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.open.fetch_sub(1, Ordering::Relaxed);
    }
}

thread_local! {
    /// This thread's connections, by database id. Released (closed) when the thread ends.
    static CONNS: RefCell<HashMap<u64, Rc<Held>>> = RefCell::new(HashMap::new());
}

/// A database file whose connections are per thread. Cheap to share (`Arc<SqliteDb>`): it holds
/// the path and settings, never a connection.
pub struct SqliteDb {
    id: u64,
    path: PathBuf,
    attach: Vec<(String, PathBuf)>,
    busy_timeout_ms: u64,
    closed: AtomicBool,
    open: Arc<AtomicUsize>,
}

impl std::fmt::Debug for SqliteDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteDb").field("path", &self.path).finish()
    }
}

impl SqliteDb {
    /// Open `path`; `setup` runs once, on the opening thread's connection. `attach` maps a schema
    /// name to another database file every connection ATTACHes (one transaction spans both).
    pub fn open(
        path: impl AsRef<Path>,
        attach: &[(&str, PathBuf)],
        setup: impl FnOnce(&Connection) -> Result<()>,
    ) -> Result<Arc<SqliteDb>> {
        let db = Arc::new(SqliteDb {
            id: crate::next_db_id(),
            path: path.as_ref().to_path_buf(),
            attach: attach.iter().map(|(a, p)| (a.to_string(), p.clone())).collect(),
            busy_timeout_ms: BUSY_TIMEOUT_MS,
            closed: AtomicBool::new(false),
            open: Arc::new(AtomicUsize::new(0)),
        });
        db.with(setup)?;
        Ok(db)
    }

    fn connect(&self) -> Result<Connection> {
        let con = Connection::open(&self.path).with_context(|| format!("open {}", self.path.display()))?;
        con.busy_timeout(std::time::Duration::from_millis(self.busy_timeout_ms))?;
        con.pragma_update(None, "journal_mode", "WAL")?;
        for (alias, p) in &self.attach {
            con.execute(
                &format!("ATTACH DATABASE ?1 AS {alias}"),
                [p.to_string_lossy().as_ref()],
            )?;
            con.pragma_update(Some(alias.as_str()), "journal_mode", "WAL")?;
        }
        Ok(con)
    }

    fn held(&self) -> Result<Rc<Held>> {
        if self.closed.load(Ordering::Acquire) {
            bail!("database {} is closed", self.path.display());
        }
        if let Some(h) = CONNS.with(|c| c.borrow().get(&self.id).cloned()) {
            return Ok(h);
        }
        let held = Rc::new(Held {
            con: self.connect()?,
            owner: crate::thread_key(),
            open: self.open.clone(),
        });
        self.open.fetch_add(1, Ordering::Relaxed);
        CONNS.with(|c| c.borrow_mut().insert(self.id, held.clone()));
        Ok(held)
    }

    /// Run `f` on the calling thread's connection (opened on first use).
    pub fn with<R, E: From<anyhow::Error>>(&self, f: impl FnOnce(&Connection) -> Result<R, E>) -> Result<R, E> {
        let held = self.held().map_err(E::from)?;
        debug_assert_eq!(
            held.owner,
            crate::thread_key(),
            "a SQLite connection is used by a thread other than its owner"
        );
        f(&held.con)
    }

    /// `BEGIN IMMEDIATE` on this thread's connection; COMMIT, or ROLLBACK on any error.
    pub fn transaction<R, E: From<anyhow::Error>>(&self, f: impl FnOnce(&Connection) -> Result<R, E>) -> Result<R, E> {
        self.with(|con| {
            con.execute_batch("BEGIN IMMEDIATE").map_err(|e| E::from(e.into()))?;
            match f(con) {
                Ok(r) => {
                    con.execute_batch("COMMIT").map_err(|e| E::from(e.into()))?;
                    Ok(r)
                }
                Err(e) => {
                    let _ = con.execute_batch("ROLLBACK");
                    Err(e)
                }
            }
        })
    }

    /// Close the calling thread's connection and refuse further use from any thread. Other
    /// threads' connections close as those threads end.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        CONNS.with(|c| c.borrow_mut().remove(&self.id));
    }

    /// How many threads hold an open connection (tests check nothing is shared or leaked).
    pub fn open_connections(&self) -> usize {
        self.open.load(Ordering::Relaxed)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    fn db(dir: &Path) -> Arc<SqliteDb> {
        SqliteDb::open(dir.join("t.db"), &[], |c| {
            c.execute_batch("CREATE TABLE IF NOT EXISTS t (thread TEXT, conn INTEGER)")?;
            anyhow::Ok(())
        })
        .unwrap()
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tn-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn each_thread_gets_its_own_connection() {
        let dir = tmp("sqlite-threads");
        let db = db(&dir);
        let n = 6;
        let barrier = Arc::new(Barrier::new(n));
        let handles: Vec<_> = (0..n)
            .map(|_| {
                let (db, barrier) = (db.clone(), barrier.clone());
                std::thread::spawn(move || {
                    // the address of the connection this thread sees, twice: stable per thread
                    let a = db.with(|c| anyhow::Ok(c as *const Connection as usize)).unwrap();
                    barrier.wait(); // every thread holds its connection at once
                    let b = db.with(|c| anyhow::Ok(c as *const Connection as usize)).unwrap();
                    assert_eq!(a, b);
                    let open = db.open_connections();
                    barrier.wait();
                    (a, open)
                })
            })
            .collect();
        let seen: Vec<(usize, usize)> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let mut addrs: Vec<usize> = seen.iter().map(|s| s.0).collect();
        addrs.sort();
        addrs.dedup();
        assert_eq!(addrs.len(), n, "two threads were handed the same connection");
        // the opening (test) thread's connection plus one per worker, all open at once
        assert!(seen.iter().all(|s| s.1 == n + 1), "{seen:?}");
        // a thread's connection closes when the thread ends
        assert_eq!(db.open_connections(), 1);
    }

    #[test]
    fn writes_from_many_threads_serialise_through_sqlite_locking() {
        let dir = tmp("sqlite-writes");
        let db = db(&dir);
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let db = db.clone();
                std::thread::spawn(move || {
                    for j in 0..25 {
                        db.transaction(|c| {
                            c.execute("INSERT INTO t VALUES (?1, ?2)", rusqlite::params![i.to_string(), j])?;
                            anyhow::Ok(())
                        })
                        .unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let n: i64 = db
            .with(|c| anyhow::Ok(c.query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(n, 200);
    }

    #[test]
    fn closed_database_refuses_use() {
        let dir = tmp("sqlite-closed");
        let db = db(&dir);
        db.close();
        assert!(db.with(|_| anyhow::Ok(())).is_err());
    }
}
