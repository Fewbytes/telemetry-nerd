//! Per-thread connections to workspace files, cached by path (design section 7, "Connections").
//!
//! Each thread keeps an LRU of [`CAPACITY`] path -> connection entries. A connection is handed
//! out only inside a closure ([`with`]), so it cannot reach another thread (`Rc<Connection>` is
//! `!Send`) nor be held across an `.await` (the closure is synchronous); nothing locks it.
//!
//! [`invalidate`] (a workspace closed or deleted) bumps the path's generation: every thread drops
//! its cached connection to that file on its next use, and reopens it only if the file is still
//! there. A connection never creates a file: [`crate::workspace_db::create`] does, once.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags};

use crate::sqlite::BUSY_TIMEOUT_MS;

/// Connections a thread keeps open at most.
pub const CAPACITY: usize = 16;

struct Entry {
    path: PathBuf,
    generation: u64,
    con: Rc<Connection>,
}

thread_local! {
    /// This thread's connections, most recently used first.
    static CACHE: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
}

fn generations() -> &'static Mutex<HashMap<PathBuf, u64>> {
    static G: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();
    G.get_or_init(Default::default)
}

fn generation(path: &Path) -> u64 {
    let g = generations().lock().unwrap_or_else(|e| e.into_inner());
    g.get(path).copied().unwrap_or(0)
}

/// Every thread's connection to `path` is dropped on that thread's next use (this thread's now).
pub fn invalidate(path: &Path) {
    {
        let mut g = generations().lock().unwrap_or_else(|e| e.into_inner());
        *g.entry(path.to_path_buf()).or_insert(0) += 1;
    }
    CACHE.with(|c| c.borrow_mut().retain(|e| e.path != path));
}

fn connect(path: &Path, attach: &[(String, PathBuf)]) -> Result<Connection> {
    if !path.exists() {
        bail!("no workspace file {}", path.display());
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let con = Connection::open_with_flags(path, flags).with_context(|| format!("open {}", path.display()))?;
    con.busy_timeout(std::time::Duration::from_millis(BUSY_TIMEOUT_MS))?;
    con.pragma_update(None, "journal_mode", "WAL")?;
    // a file made before the table existed (0.3 pre-releases) gets it here
    con.execute_batch(crate::workspace_db::DELIVERIES_DDL)?;
    for (alias, p) in attach {
        con.execute(
            &format!("ATTACH DATABASE ?1 AS {alias}"),
            [p.to_string_lossy().as_ref()],
        )?;
        con.pragma_update(Some(alias.as_str()), "journal_mode", "WAL")?;
    }
    Ok(con)
}

fn get(path: &Path, attach: &[(String, PathBuf)]) -> Result<Rc<Connection>> {
    let generation = generation(path);
    let hit = CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let i = c.iter().position(|e| e.path == path)?;
        let e = c.remove(i);
        if e.generation != generation {
            return None;
        }
        let con = e.con.clone();
        c.insert(0, e);
        Some(con)
    });
    if let Some(con) = hit {
        return Ok(con);
    }
    let con = Rc::new(connect(path, attach)?);
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        c.insert(
            0,
            Entry {
                path: path.to_path_buf(),
                generation,
                con: con.clone(),
            },
        );
        c.truncate(CAPACITY);
    });
    Ok(con)
}

/// Run `f` on this thread's connection to the workspace file `path` (opened on first use, with
/// `attach` ATTACHed). The file must exist.
pub fn with<R, E: From<anyhow::Error>>(
    path: &Path,
    attach: &[(String, PathBuf)],
    f: impl FnOnce(&Connection) -> Result<R, E>,
) -> Result<R, E> {
    let con = get(path, attach).map_err(E::from)?;
    f(&con)
}

/// How many connections this thread holds (tests).
pub fn cached_here() -> usize {
    CACHE.with(|c| c.borrow().len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tn-store-pool-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn file(dir: &Path, n: usize) -> PathBuf {
        let p = crate::workspace_db::path(dir, &format!("w_{n}"));
        crate::workspace_db::create(&p).unwrap();
        p
    }

    fn addr(path: &Path) -> usize {
        with(path, &[], |c| anyhow::Ok(c as *const Connection as usize)).unwrap()
    }

    #[test]
    fn a_thread_reuses_its_connection_and_keeps_at_most_capacity() {
        let dir = tmp("lru");
        let files: Vec<PathBuf> = (0..CAPACITY + 2).map(|i| file(&dir, i)).collect();
        std::thread::spawn(move || {
            let first = addr(&files[0]);
            assert_eq!(addr(&files[0]), first);
            for f in &files {
                addr(f);
            }
            assert_eq!(cached_here(), CAPACITY);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn threads_never_share_a_connection() {
        let dir = tmp("threads");
        let f = Arc::new(file(&dir, 0));
        let a = addr(&f);
        let g = f.clone();
        // the other thread's connection is alive at once with this one: a different address
        let b = std::thread::spawn(move || {
            let b = addr(&g);
            (b, cached_here())
        })
        .join()
        .unwrap();
        assert_ne!(a, b.0);
        assert_eq!(b.1, 1);
    }

    #[test]
    fn an_invalidated_file_is_reopened_only_while_it_exists() {
        let dir = tmp("gone");
        let f = file(&dir, 0);
        with(&f, &[], |c| {
            c.execute("INSERT INTO settings VALUES ('k', 'v')", [])?;
            anyhow::Ok(())
        })
        .unwrap();
        let g = f.clone();
        // another thread caches a connection, then the file is invalidated and removed
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let (back, done) = std::sync::mpsc::channel::<bool>();
        let h = std::thread::spawn(move || {
            addr(&g);
            back.send(true).unwrap();
            rx.recv().unwrap();
            back.send(with(&g, &[], |_| anyhow::Ok(())).is_err()).unwrap();
        });
        assert!(done.recv().unwrap());
        invalidate(&f);
        std::fs::remove_dir_all(f.parent().unwrap()).unwrap();
        tx.send(()).unwrap();
        assert!(done.recv().unwrap(), "a stale connection served a deleted file");
        h.join().unwrap();
        assert!(with(&f, &[], |_| anyhow::Ok(())).is_err());
        assert!(!f.exists(), "opening created the file again");
    }
}
