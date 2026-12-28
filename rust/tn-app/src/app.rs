//! The application state every MCP tool and HTTP route shares: the stores, the event logs,
//! presence and the dataset pins. There is no "current workspace": every call names the
//! workspace it reads or writes (design-docs/workspace-scoping.md decision 1).
//!
//! Stores (design section 7): `daemon.db` (global, [`App::global`] / [`App::global_tx`]) and one
//! file per workspace ([`App::ws`] / [`App::ws_tx`]), each connection per thread (tn-store).
//! Async code calls [`App::blocking`], which runs the closure on tokio's blocking pool, so no
//! connection is ever held across an `.await`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, OptionalExtension};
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
    /// daemon.db (catalog.db ATTACHed as `catalog`)
    pub db: Arc<SqliteDb>,
    /// what a workspace file's connections ATTACH: daemon.db as `daemon`, catalog.db as `catalog`
    ws_attach: Vec<(String, PathBuf)>,
    /// series.duckdb: datasets (per-thread connections, as `db`)
    pub duck: Arc<DuckDb>,
    pub log: EventLog,
    /// mints object ids (`tn_model::ids`): the clock's milliseconds, `TN_ID_SEED`'s random bits
    ids: Mutex<tn_model::ids::IdGen>,
    /// Phase 2 only (ukbj.4 moves it into each tab's URL): the workspace the UI tabs show, set
    /// by `POST /api/workspaces/{id}/open`. HTTP routes that name no workspace read it; agents
    /// never do.
    ui_view: Mutex<String>,
    /// datasets the calls in flight made or use: the dataset GC skips them
    pub pins: Arc<crate::pins::Pins>,
    /// Control frames for UI sockets (`{"kind": "workspace" | "view", ...}`).
    ui_frames: broadcast::Sender<Value>,
    ui_sockets: Arc<AtomicUsize>,
    pub presence: Presence,
    pub(crate) dispatch: crate::channel::Dispatch,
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
        std::fs::create_dir_all(settings.data_dir.join("workspaces"))?;
        let legacy = settings.data_dir.join("workspace.db");
        if legacy.exists() {
            tracing::warn!(
                "{} is a telemetry-nerd 0.2 workspace file: 0.3 does not read it (no migration; see \
                 docs/upgrading-0.3.md). It is left in place.",
                legacy.display()
            );
        }
        let ids = tn_model::ids::IdGen::from_env().map_err(anyhow::Error::msg)?;
        let catalog = crate::catalog::catalog_path(&settings);
        let daemon_path = settings.data_dir.join("daemon.db");
        let db = tn_store::daemon_db::open(&daemon_path, &[("catalog", catalog.clone())], |con| {
            tn_catalog::db::create_schema(con, "catalog")?;
            tn_catalog::db::upgrade(con, "catalog", false)
        })?;
        let ws_attach = vec![("daemon".to_string(), daemon_path), ("catalog".to_string(), catalog)];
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
            ws_attach,
            duck,
            log: EventLog::new(clock),
            ids: Mutex::new(ids),
            ui_view: Mutex::new(String::new()),
            pins: Default::default(),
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
        });
        crate::workspaces::recover(&app)?;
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

    // stores ---------------------------------------------------------------------------

    /// Run `f` on this thread's connection to daemon.db.
    pub fn global<R>(&self, f: impl FnOnce(&Connection) -> Result<R>) -> Result<R> {
        self.db.with(f)
    }

    /// A daemon.db write transaction; its events go to the global log and fan out after COMMIT.
    pub fn global_tx<R>(&self, f: impl FnOnce(&Tx<'_>) -> Result<R>) -> Result<R> {
        self.db.with(|con| self.log.transaction(con, None, f))
    }

    /// `<data_dir>/workspaces/<wid>/workspace.db`.
    pub fn workspace_file(&self, wid: &str) -> PathBuf {
        tn_store::workspace_db::path(&self.settings.data_dir, wid)
    }

    /// `<data_dir>/workspaces/<wid>`.
    pub fn workspace_dir(&self, wid: &str) -> PathBuf {
        tn_store::workspace_db::dir(&self.settings.data_dir, wid)
    }

    fn file_of(&self, wid: &str) -> Result<PathBuf> {
        if !tn_model::ids::is_id(tn_model::ids::Kind::Workspace, wid) {
            return Err(AppError::not_found(format!("workspace {wid} not found")));
        }
        Ok(self.workspace_file(wid))
    }

    /// Run `f` on this thread's connection to workspace `wid`'s file (open or closed: a closed
    /// workspace is read-only, not hidden). Refused for an unknown workspace or one being
    /// deleted.
    pub fn ws<R>(&self, wid: &str, f: impl FnOnce(&Connection) -> Result<R>) -> Result<R> {
        let file = self.file_of(wid)?;
        let state = self.state(wid)?;
        if state == "deleting" {
            return Err(deleting(wid));
        }
        tn_store::pool::with(&file, &self.ws_attach, f)
    }

    /// A write transaction on workspace `wid`'s file; its events go to that workspace's log and
    /// fan out after COMMIT. R1's commit-time check: the registry row is read inside the
    /// transaction, whose lock covers the attached daemon.db, so a workspace closed or deleted
    /// while the call ran refuses the write (spec `bug_write_closed`). Marks the workspace used.
    pub fn ws_tx<R>(&self, wid: &str, f: impl FnOnce(&Tx<'_>) -> Result<R>) -> Result<R> {
        self.ws_write(wid, true, f)
    }

    /// [`App::ws_tx`] that a closed workspace accepts too: bookkeeping that is not a change of
    /// its content (delivery cursors, the close and reopen themselves).
    pub fn ws_tx_bookkeeping<R>(&self, wid: &str, f: impl FnOnce(&Tx<'_>) -> Result<R>) -> Result<R> {
        self.ws_write(wid, false, f)
    }

    fn ws_write<R>(&self, wid: &str, content: bool, f: impl FnOnce(&Tx<'_>) -> Result<R>) -> Result<R> {
        let file = self.file_of(wid)?;
        let now = self.now_ms();
        tn_store::pool::with(&file, &self.ws_attach, |con| {
            self.log.transaction(con, Some(wid), |tx| {
                let state: Option<String> = tx
                    .query_row("SELECT state FROM daemon.workspaces WHERE id = ?1", [wid], |r| r.get(0))
                    .optional()?;
                match state.as_deref() {
                    None => return Err(AppError::not_found(format!("workspace {wid} not found"))),
                    Some("deleting") => return Err(deleting(wid)),
                    Some("closed") if content => return Err(closed(wid)),
                    _ => {}
                }
                if content {
                    crate::workspaces::touch(tx, wid, now)?;
                }
                f(tx)
            })
        })
    }

    /// The registry state of `wid` (`open`, `closed`, `deleting`); NotFound when it has none.
    pub fn state(&self, wid: &str) -> Result<String> {
        self.global(|con| {
            con.query_row("SELECT state FROM workspaces WHERE id = ?1", [wid], |r| r.get(0))
                .optional()?
                .ok_or_else(|| AppError::not_found(format!("workspace {wid} not found")))
        })
    }

    /// Drop every thread's cached connection to `wid`'s file (closed or deleted).
    pub(crate) fn drop_connections(&self, wid: &str) {
        tn_store::pool::invalidate(&self.workspace_file(wid));
    }

    /// Pin `dataset` for the current call (the dataset GC skips it until the call ends).
    pub fn pin(&self, dataset: &str) {
        match crate::pins::current() {
            Some(p) => p.pin(dataset),
            None => tracing::debug!("{dataset} used outside any call: not pinned"),
        }
    }

    /// The workspace the UI shows (phase 2; see `ui_view`).
    pub fn ui_view(&self) -> String {
        self.ui_view.lock().map(|a| a.clone()).unwrap_or_default()
    }

    pub(crate) fn set_ui_view(&self, wid: &str) {
        if let Ok(mut a) = self.ui_view.lock() {
            *a = wid.to_string();
        }
    }

    /// Run blocking app code (every store call) off the async runtime, with the current call's
    /// cancel flag and dataset pins (a call of its own when there is none).
    pub async fn blocking<R: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce(&App) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let app = self.clone();
        let flag = crate::cancel::task_flag();
        let pins = crate::pins::task_pins().unwrap_or_else(|| crate::pins::CallPins::new(self.pins.clone()));
        tokio::task::spawn_blocking(move || {
            let _cancel = crate::cancel::enter(flag);
            let _pins = crate::pins::enter(pins);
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

    /// `{"kind": "workspace", "active": <info>}`: what the UI shows changed (phase 2: the UI
    /// view moved, or the viewed workspace was renamed, closed or deleted). Only when `wid` is
    /// the UI view, or is None (the view itself moved).
    pub(crate) fn notify_ui_view(&self, wid: Option<&str>) -> Result<()> {
        let view = self.ui_view();
        if wid.is_some_and(|w| w != view) || view.is_empty() {
            return Ok(());
        }
        let info = self.global(|con| crate::workspaces::get(self, con, &view))?;
        self.notify_ui(json!({"kind": "workspace", "active": crate::workspaces::ui_json(&info)}));
        Ok(())
    }

    /// `/api/health`.
    pub fn health(&self) -> Result<Value> {
        let last = self.global(|con| self.log.last_seq(con))?;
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

pub(crate) fn deleting(wid: &str) -> AppError {
    AppError::invalid(format!("{wid} is being deleted"))
}

/// R7: a closed workspace is read-only.
pub(crate) fn closed(wid: &str) -> AppError {
    AppError::invalid(format!(
        "{wid} is closed: workspace_reopen it or workspace_switch to another"
    ))
}
