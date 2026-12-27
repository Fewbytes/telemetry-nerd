//! DuckDB, one connection per thread (port of `datasets/db.py: ThreadConnections`).
//!
//! A DuckDB file is opened read-write by one process, once: the process holds one database
//! instance, and every thread gets its own connection to it, made by `try_clone()` of the root
//! connection (Python: `root.cursor()`). The root connection is a factory only: after setup it
//! never runs a statement. It sits behind a mutex because cloning needs `&Connection`; the lock
//! guards the clone, never a query, and no thread ever uses another thread's connection.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};
use duckdb::Connection;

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
    static CONNS: RefCell<HashMap<u64, Rc<Held>>> = RefCell::new(HashMap::new());
    /// open [`DuckDb::transaction`]s on this thread
    static IN_TX: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Counts an open transaction on this thread while it lives (a panic included).
struct TxMark;

impl TxMark {
    fn new() -> TxMark {
        IN_TX.with(|c| c.set(c.get() + 1));
        TxMark
    }
}

impl Drop for TxMark {
    fn drop(&mut self) {
        IN_TX.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

/// The root connection, a factory for per-thread connections. `duckdb::Connection` is `Send`;
/// the mutex makes the factory `Sync`. It is only ever locked to `try_clone()`.
struct Factory(Mutex<Connection>);

pub struct DuckDb {
    id: u64,
    path: PathBuf,
    root: Factory,
    open: Arc<AtomicUsize>,
    /// Write transactions run one at a time: DuckDB's optimistic concurrency fails a commit
    /// that inserts a key another thread's open transaction also inserted (two queries storing
    /// the same series concurrently), where Python's one serialised connection never conflicts.
    /// Held only for the synchronous transaction, never across an await; it guards no
    /// connection (each thread still uses its own).
    writes: Mutex<()>,
}

impl DuckDb {
    /// Open (or create) `path`; `setup` runs once on the opening thread's own connection.
    pub fn open(path: impl AsRef<Path>, setup: impl FnOnce(&Connection) -> Result<()>) -> Result<Arc<DuckDb>> {
        let path = path.as_ref().to_path_buf();
        let root = open_connection(&path).with_context(|| format!("open {}", path.display()))?;
        let db = Arc::new(DuckDb {
            id: crate::next_db_id(),
            path,
            root: Factory(Mutex::new(root)),
            open: Arc::new(AtomicUsize::new(0)),
            writes: Mutex::new(()),
        });
        db.with(setup)?;
        Ok(db)
    }

    fn held(&self) -> Result<Rc<Held>> {
        if let Some(h) = CONNS.with(|c| c.borrow().get(&self.id).cloned()) {
            return Ok(h);
        }
        let con = {
            let root = self.root.0.lock().map_err(|_| anyhow!("duckdb factory poisoned"))?;
            root.try_clone()?
        };
        let held = Rc::new(Held {
            con,
            owner: crate::thread_key(),
            open: self.open.clone(),
        });
        self.open.fetch_add(1, Ordering::Relaxed);
        CONNS.with(|c| c.borrow_mut().insert(self.id, held.clone()));
        Ok(held)
    }

    /// Run `f` on the calling thread's connection (made on first use).
    pub fn with<R, E: From<anyhow::Error>>(&self, f: impl FnOnce(&Connection) -> Result<R, E>) -> Result<R, E> {
        let held = self.held().map_err(E::from)?;
        debug_assert_eq!(
            held.owner,
            crate::thread_key(),
            "a DuckDB connection is used by a thread other than its owner"
        );
        f(&held.con)
    }

    /// BEGIN; COMMIT, or ROLLBACK on any error.
    pub fn transaction<R, E: From<anyhow::Error>>(&self, f: impl FnOnce(&Connection) -> Result<R, E>) -> Result<R, E> {
        // a poisoned lock only means another writer panicked; its transaction rolled back
        let _one_writer = self.writes.lock().unwrap_or_else(|p| p.into_inner());
        let _mark = TxMark::new();
        self.with(|con| {
            con.execute_batch("BEGIN TRANSACTION").map_err(|e| E::from(e.into()))?;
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

    /// Whether this thread is inside a [`Self::transaction`]: what it reads may be its own
    /// uncommitted writes. (duckdb-rs's `is_autocommit` is always true.)
    pub fn in_transaction(&self) -> bool {
        IN_TX.with(|c| c.get() > 0)
    }

    pub fn open_connections(&self) -> usize {
        self.open.load(Ordering::Relaxed)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// DuckDB's official static libraries leave each extension in its own archive; nothing is
/// registered until `duckdb_register_static_extension` is called with the extension's describe
/// function (duckdb_static_extension.h). Without this the daemon would autoinstall icu and
/// parquet from extensions.duckdb.org at runtime. Call before the first database opens.
pub fn register_static_extensions() {
    use std::sync::Once;
    #[repr(C)]
    struct Descriptor {
        _private: [u8; 0],
    }
    type Describe = unsafe extern "C" fn(*mut Descriptor) -> i32;
    unsafe extern "C" {
        fn duckdb_register_static_extension(describe: Describe) -> i32;
        fn duckdb_extension_core_functions_describe(d: *mut Descriptor) -> i32;
        fn duckdb_extension_parquet_describe(d: *mut Descriptor) -> i32;
        fn duckdb_extension_icu_describe(d: *mut Descriptor) -> i32;
        fn duckdb_extension_json_describe(d: *mut Descriptor) -> i32;
    }
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let all: [(&str, Describe); 4] = [
            ("core_functions", duckdb_extension_core_functions_describe),
            ("parquet", duckdb_extension_parquet_describe),
            ("icu", duckdb_extension_icu_describe),
            ("json", duckdb_extension_json_describe),
        ];
        for (name, describe) in all {
            // SAFETY: DuckDB's C API; describe functions come from the linked extension archives.
            let rc = unsafe { duckdb_register_static_extension(describe) };
            assert_eq!(rc, 0, "duckdb: registering the static {name} extension failed");
        }
    });
}

/// DuckDB's settings for every database the daemon opens: the extensions are linked in, and
/// DuckDB never fetches one at runtime (no network, and a static musl binary cannot dlopen).
pub fn config() -> duckdb::Result<duckdb::Config> {
    register_static_extensions();
    duckdb::Config::default()
        .with("autoinstall_known_extensions", "false")?
        .with("allow_community_extensions", "false")
}

/// Open the DuckDB file at `path` with [`config`] (the caller's thread's own connection).
pub fn open_connection(path: &Path) -> duckdb::Result<Connection> {
    Connection::open_with_flags(path, config()?)
}

/// An in-memory DuckDB with [`config`].
pub fn open_in_memory() -> duckdb::Result<Connection> {
    Connection::open_in_memory_with_flags(config()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn each_thread_gets_its_own_connection_to_one_instance() {
        let dir = std::env::temp_dir().join(format!("tn-store-duck-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = DuckDb::open(dir.join("s.duckdb"), |c| {
            c.execute_batch("CREATE TABLE t (i INTEGER)")?;
            anyhow::Ok(())
        })
        .unwrap();
        let n = 4;
        let barrier = Arc::new(Barrier::new(n));
        let handles: Vec<_> = (0..n)
            .map(|i| {
                let (db, barrier) = (db.clone(), barrier.clone());
                std::thread::spawn(move || {
                    let addr = db
                        .with(|c| {
                            c.execute("INSERT INTO t VALUES (?)", [i as i32])?;
                            anyhow::Ok(c as *const Connection as usize)
                        })
                        .unwrap();
                    barrier.wait();
                    let open = db.open_connections();
                    barrier.wait();
                    (addr, open)
                })
            })
            .collect();
        let seen: Vec<(usize, usize)> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let mut addrs: Vec<usize> = seen.iter().map(|s| s.0).collect();
        addrs.sort();
        addrs.dedup();
        assert_eq!(addrs.len(), n);
        assert!(seen.iter().all(|s| s.1 == n + 1), "{seen:?}");
        // one instance: every thread's insert is visible to every other connection
        let count: i64 = db
            .with(|c| anyhow::Ok(c.query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(count, n as i64);
        assert_eq!(db.open_connections(), 1);
    }
}
