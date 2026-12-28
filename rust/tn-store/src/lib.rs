//! Telemetry Nerd stores (spec section 3.5; design-docs/workspace-scoping.md section 7): SQLite
//! `daemon.db` (global) and `workspaces/<wid>/workspace.db` (one per workspace), DuckDB
//! `series.duckdb`.
//!
//! **One connection per thread, never shared, with or without a lock** (user rule; Python's
//! `sqlite_db.SqliteDB` and `datasets.db.ThreadConnections`). Both stores hand out a connection
//! only inside a closure (`with`): the reference cannot outlive the call, cannot reach another
//! thread (`rusqlite::Connection` and `duckdb::Connection` are `!Sync`, so `&Connection` is
//! `!Send`), and cannot be held across an `.await` (the closure is synchronous). Each thread
//! opens its own connection on first use and keeps it in thread-local storage until the thread
//! ends. A debug assertion checks, on every use, that the connection belongs to the calling
//! thread.

pub mod daemon_db;
pub mod duck;
pub mod pool;
pub mod sqlite;
pub mod workspace_db;

pub use duck::DuckDb;
pub use sqlite::SqliteDb;

use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DB: AtomicU64 = AtomicU64::new(1);

/// A process-unique id for one opened database (the key of the thread-local connection maps).
pub(crate) fn next_db_id() -> u64 {
    NEXT_DB.fetch_add(1, Ordering::Relaxed)
}

/// The calling thread's id as a number (for the ownership debug assertion).
pub(crate) fn thread_key() -> std::thread::ThreadId {
    std::thread::current().id()
}
