//! Shared fixtures: an App on a fresh data dir (compute off, no source), datasets put straight
//! into the store, panels and code nodes made as their tools make them.

use std::sync::Arc;

use serde_json::{Value, json};
use tn_model::series::{Bucket, FetchResult, SeriesRow};
use tn_model::time::TimeRange;

use crate::app::{App, Settings};
use crate::clock::Clock;
use crate::dataset_store::{self, Lineage, PutOptions};
use crate::error::AppError;
use crate::{objects, panels, workspaces};

pub const STEP: i64 = 60_000;
pub const NOW: i64 = 6_000_000_000;

pub fn open(name: &str) -> Arc<App> {
    let dir = std::env::temp_dir().join(format!("tn-app-mtew-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let settings = Settings {
        data_dir: dir,
        ui_url: "http://x".into(),
        version: "0".into(),
        commit: "0".into(),
        compute_off: true,
        catalog: false,
        source_url: None,
        source_flavor: None,
        resolution_ms: None,
    };
    App::open(settings, Clock::frozen(NOW)).unwrap()
}

fn fetched() -> FetchResult {
    let b = |ts, avg| Bucket {
        ts_ms: ts,
        series_id: "s0".into(),
        avg: Some(avg),
        min: Some(avg),
        max: Some(avg),
        count: Some(4),
    };
    FetchResult {
        buckets: (1..=10).map(|i| b(i * STEP, 1.0 + i as f64)).collect(),
        series: vec![SeriesRow {
            series_id: "s0".into(),
            labels: r#"{"job":"api"}"#.into(),
        }],
        ..FetchResult::default()
    }
}

/// A complete series dataset of `up` (derived from `parents` when given).
pub fn series(app: &App, parents: &[&str]) -> String {
    let rng = TimeRange::new(0, 11 * STEP).unwrap();
    let lineage = (!parents.is_empty()).then(|| Lineage {
        producer: json!({"kind": "code", "description": "derived"}),
        parents: parents.iter().map(|p| p.to_string()).collect(),
        ..Default::default()
    });
    let o = PutOptions {
        lineage,
        ..PutOptions::default()
    };
    dataset_store::put(app, "default", "up", rng, STEP, 15_000, &fetched(), o)
        .unwrap()
        .id
}

pub fn dataset_exists(app: &App, id: &str) -> bool {
    crate::findings::exists(app, id).unwrap()
}

/// The agent the tests call as.
pub const AGENT: &str = "test";

/// The workspace [`AGENT`] is bound to (bound now to the most recently used one when new).
pub fn bound(app: &App) -> String {
    workspaces::binding(app, AGENT).unwrap()
}

/// A panel in `wid` on `datasets`, logged as `show` logs it.
pub fn panel(app: &App, wid: &str, question: &str, datasets: &[&str]) -> String {
    let ids: Vec<String> = datasets.iter().map(|d| d.to_string()).collect();
    app.ws_tx(wid, |tx| {
        let p = panels::create(app, tx, question, &json!({}), &ids)?;
        app.log.append(
            tx,
            "claude",
            "panel.created",
            Some(&p.id),
            json!({"question": p.question}),
        )?;
        Ok(p.id.into_string())
    })
    .unwrap()
}

/// A finished code node in `wid` (as run_code leaves it) with its run dir.
pub fn code_node(app: &App, wid: &str, inputs: &[&str], outputs: &[&str]) -> String {
    let id = app
        .ws_tx(wid, |tx| {
            let id = app.mint(tn_model::ids::Kind::Code);
            let node = json!({
                "id": id, "code": "x = 1", "inputs": inputs, "status": "ok", "author": "claude",
                "created_at_ms": app.now_ms(), "finished_at_ms": app.now_ms(), "timeout_s": null,
                "rerun_of": null, "exec_status": "ok", "duration_s": 0.1, "stdout": "",
                "stderr": "", "result": null, "error": null, "traceback": null, "restarted": false,
                "truncated": false,
                "outputs": outputs.iter().map(|d| json!({"name": "out", "dataset": d})).collect::<Vec<_>>(),
                "issues": [],
            });
            objects::insert(tx, "code", &node, None)?;
            app.log
                .append(tx, "claude", "code.started", Some(&id), json!({"inputs": inputs}))?;
            Ok(id)
        })
        .unwrap();
    let run = app.run_dir(wid, &id).unwrap();
    std::fs::create_dir_all(run.join("outputs")).unwrap();
    std::fs::write(run.join("run.json"), "{}").unwrap();
    id
}

/// Create workspace `title`, [`AGENT`] bound to it; its id.
pub fn new_workspace(app: &App, title: &str) -> String {
    let out = app.workspace_create(Some(AGENT), title, None, "claude").unwrap();
    out["workspace"]["id"].as_str().unwrap().to_string()
}

/// Close `wid` (what delete requires).
pub fn put_away(app: &App, wid: &str) {
    app.workspace_close(wid, "claude").unwrap();
}

/// The rows of workspace table `table` in `wid`'s file.
pub fn rows(app: &App, table: &str, wid: &str) -> i64 {
    app.ws(wid, |con| {
        Ok(con.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?)
    })
    .unwrap()
}

pub fn info(app: &App, wid: &str) -> crate::Result<workspaces::WorkspaceInfo> {
    app.global(|con| workspaces::get(app, con, wid))
}

/// The refusal's message, asserting it is a `ValueError` (Invalid).
pub fn invalid<T: std::fmt::Debug>(r: crate::Result<T>) -> String {
    match r {
        Err(AppError::Invalid(m)) => m,
        other => panic!("expected a ValueError refusal, got {other:?}"),
    }
}

pub fn not_found<T: std::fmt::Debug>(r: crate::Result<T>) {
    match r {
        Err(AppError::NotFound(_)) => {}
        other => panic!("expected NotFound, got {other:?}"),
    }
}

/// A well-formed id of `prefix`'s kind that names nothing.
pub fn unknown_id(prefix: &str) -> String {
    format!("{prefix}_zzzzzzzzzzzzzzzz")
}

pub fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// `workspace_switch` for [`AGENT`] as the tools call it (async: the switch restores recorded
/// sources), on a current-thread runtime of its own.
pub fn switch(app: &Arc<App>, wid: &str, actor: &str) -> crate::error::Result<serde_json::Map<String, Value>> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(workspaces::workspace_switch(app, AGENT, wid, actor))
}
