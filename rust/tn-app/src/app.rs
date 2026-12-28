//! The application state every MCP tool and HTTP route shares (the Python `TelemetryService`
//! plus its `WorkspaceService`): the stores, the event log, the active workspace and presence.
//!
//! Connection rule (tn-store): `App` holds database *handles*; each blocking thread opens its
//! own connection on first use. Async code calls [`App::blocking`], which runs the closure on
//! tokio's blocking pool, so no connection is ever held across an `.await`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use serde_json::{Value, json};
use tn_store::{DuckDb, SqliteDb};
use tokio::sync::broadcast;

use crate::clock::Clock;
use crate::error::{AppError, Result};
use crate::events::{EventLog, Tx};
use crate::presence::Presence;

/// What the daemon was started with (the parts tn-app reads).
#[derive(Clone, Debug)]
pub struct Settings {
    pub data_dir: PathBuf,
    /// The UI's base URL (`TN_PUBLIC_URL`, else `http://<host>:<port>`), no trailing slash.
    pub ui_url: String,
    pub version: String,
    pub commit: String,
    /// `TN_COMPUTE=off`: no compute workers (agent-only mode).
    pub compute_off: bool,
    pub catalog: bool,
    pub source_url: Option<String>,
    pub source_flavor: Option<String>,
    /// `TN_RESOLUTION`: the default source's configured resolution (None: learned)
    pub resolution_ms: Option<i64>,
}

pub struct App {
    pub settings: Settings,
    pub clock: Clock,
    pub db: Arc<SqliteDb>,
    /// series.duckdb: datasets (per-thread connections, as `db`)
    pub duck: Arc<DuckDb>,
    pub log: EventLog,
    /// mints object ids (`tn_model::ids`): the clock's milliseconds, `TN_ID_SEED`'s random bits
    ids: Mutex<tn_model::ids::IdGen>,
    active: Mutex<String>,
    /// Control frames for UI sockets (`{"kind": "workspace" | "view", ...}`).
    ui_frames: broadcast::Sender<Value>,
    ui_sockets: Arc<AtomicUsize>,
    pub presence: Presence,
    pub(crate) dispatch: crate::channel::Dispatch,
    /// ids a delete is sweeping right now
    pub(crate) deleting: Mutex<Vec<String>>,
    /// live sources by name
    pub sources: crate::sources::Sources,
    /// the chunked series cache (series.duckdb cache_*)
    pub cache: crate::cache::SeriesCache,
    /// measured scrape intervals by (source, selector): (measured at, interval, why none)
    pub scrape_cache: crate::card::ScrapeCache,
    /// `entities` answers for a minute (`EntityOps._cache`)
    pub entity_cache: crate::entities::EntityCache,
    /// the compute bridge: worker pool, input cache, answer memo (spec 2, 3)
    pub compute: Arc<crate::compute::Compute>,
    /// committed dataset metas and series names, by id (immutable until deleted)
    pub datasets: crate::datasets::DatasetCache,
    /// tier-2 runs in flight
    pub code: crate::code::CodeState,
    /// operating profiles being computed (shared by concurrent callers)
    pub profile_jobs: crate::profile_compute::Jobs,
    /// this App, for synchronous code that has to start async work (`App::arc`)
    me: std::sync::Weak<App>,
}

impl App {
    pub fn open(settings: Settings, clock: Clock) -> anyhow::Result<Arc<App>> {
        std::fs::create_dir_all(&settings.data_dir)?;
        let mut ids = tn_model::ids::IdGen::from_env().map_err(anyhow::Error::msg)?;
        let db = tn_store::workspace_db::open_attached(
            &settings.data_dir.join("workspace.db"),
            &[("catalog", crate::catalog::catalog_path(&settings))],
            clock.now_ms(),
            || ids.mint(tn_model::ids::Kind::Workspace, clock.now_ms()),
            |con| {
                tn_catalog::db::create_schema(con, "catalog")?;
                let moved = tn_catalog::db::move_legacy(con, "catalog")?;
                tn_catalog::db::upgrade(con, "catalog", moved)
            },
        )?;
        let active: String = db.with(|con| -> anyhow::Result<String> {
            Ok(con.query_row(
                "SELECT id FROM workspaces ORDER BY opened_at_ms DESC, rowid LIMIT 1",
                [],
                |r| r.get(0),
            )?)
        })?;
        let duck = crate::datasets::open_series(&settings.data_dir)?;
        let (ui_frames, _) = broadcast::channel(100);
        let compute = Arc::new(crate::compute::Compute::new(
            &settings.data_dir,
            &settings.version,
            settings.compute_off,
        ));
        let app = Arc::new_cyclic(|me| App {
            me: me.clone(),
            settings,
            clock,
            db,
            duck,
            log: EventLog::new(clock),
            ids: Mutex::new(ids),
            active: Mutex::new(active),
            ui_frames,
            ui_sockets: Arc::new(AtomicUsize::new(0)),
            presence: Presence::new(clock),
            dispatch: Default::default(),
            sources: Default::default(),
            cache: Default::default(),
            scrape_cache: Default::default(),
            entity_cache: Default::default(),
            compute,
            datasets: Default::default(),
            code: Default::default(),
            profile_jobs: Default::default(),
            deleting: Mutex::new(Vec::new()),
        });
        crate::catalog_wire::install_all();
        crate::sources::load(&app)?;
        crate::sources::attach_default(&app)?;
        Ok(app)
    }

    /// The `Arc` this App lives in (always alive while `&self` is).
    pub fn arc(&self) -> Arc<App> {
        self.me.upgrade().expect("the App is alive")
    }

    /// Run async work from a synchronous caller on a blocking thread (a tool or route body):
    /// never hold a store connection while it runs.
    pub fn block_on<F: std::future::Future>(&self, f: F) -> F::Output {
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f))
    }

    pub fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    /// A new id of `kind` (`tn_model::ids`), stamped with the clock's now.
    pub fn mint(&self, kind: tn_model::ids::Kind) -> String {
        let now = self.now_ms();
        match self.ids.lock() {
            Ok(mut g) => g.mint(kind, now),
            Err(poisoned) => poisoned.into_inner().mint(kind, now),
        }
    }

    /// `mint`, typed.
    pub fn mint_id<T: tn_model::ids::TypedId>(&self) -> T {
        let now = self.now_ms();
        match self.ids.lock() {
            Ok(mut g) => g.mint_typed(now),
            Err(poisoned) => poisoned.into_inner().mint_typed(now),
        }
    }

    pub fn active(&self) -> String {
        self.active.lock().map(|a| a.clone()).unwrap_or_default()
    }

    pub(crate) fn set_active(&self, wid: &str) {
        if let Ok(mut a) = self.active.lock() {
            *a = wid.to_string();
        }
    }

    /// Run `f` on this thread's connection to workspace.db.
    pub fn with<R>(&self, f: impl FnOnce(&Connection) -> Result<R>) -> Result<R> {
        self.db.with(f)
    }

    /// A write transaction whose events fan out after COMMIT.
    pub fn tx<R>(&self, f: impl FnOnce(&Tx<'_>) -> Result<R>) -> Result<R> {
        self.db.with(|con| self.log.transaction(con, f))
    }

    /// Run blocking app code (every store call) off the async runtime.
    pub async fn blocking<R: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce(&App) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let app = self.clone();
        let flag = crate::cancel::task_flag();
        tokio::task::spawn_blocking(move || {
            let _cancel = crate::cancel::enter(flag);
            f(&app)
        })
        .await
        .map_err(|e| AppError::Internal(format!("worker thread failed: {e}")))?
    }

    // UI control frames ----------------------------------------------------------------

    pub fn subscribe_ui(&self) -> UiSubscription {
        self.ui_sockets.fetch_add(1, Ordering::Relaxed);
        UiSubscription {
            rx: self.ui_frames.subscribe(),
            count: self.ui_sockets.clone(),
        }
    }

    pub fn ui_socket_count(&self) -> usize {
        self.ui_sockets.load(Ordering::Relaxed)
    }

    pub fn notify_ui(&self, frame: Value) {
        let _ = self.ui_frames.send(frame);
    }

    /// `{"kind": "workspace", "active": <info>}` after a switch, update or delete.
    pub(crate) fn notify_workspace(&self, con: &Connection) -> Result<()> {
        let info = crate::workspaces::get(con, &self.active())?;
        self.notify_ui(json!({"kind": "workspace", "active": info.to_json()}));
        Ok(())
    }

    /// `/api/health`.
    pub fn health(&self) -> Result<Value> {
        let last = self.with(|con| self.log.last_seq(con))?;
        let compute = self.compute.status();
        Ok(json!({
            "ok": true,
            "version": self.settings.version,
            "commit": self.settings.commit,
            "last_seq": last,
            "catalog": self.settings.catalog,
            "compute": compute,
        }))
    }
}

/// A UI socket's control-frame subscription; dropping it lowers the socket count.
pub struct UiSubscription {
    pub rx: broadcast::Receiver<Value>,
    count: Arc<AtomicUsize>,
}

impl Drop for UiSubscription {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::Relaxed);
    }
}
