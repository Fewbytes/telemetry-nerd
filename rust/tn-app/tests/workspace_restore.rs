//! workspace_switch restores the sources a workspace recorded (card pyg7; `core/workspaces.py`
//! `restore_sources`, the deleted tests/unit/test_workspace_ops.py): each recorded source answers
//! restored, connected, conflict, failed or (a no-op switch, nothing probed) disconnected.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use tn_app::clock::Clock;
use tn_app::{App, Settings, pyjson, sources, workspaces};
use tn_sources::spec::{self, SourceSpec};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tn-restore-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn open(data_dir: &Path) -> Arc<App> {
    let settings = Settings {
        data_dir: data_dir.to_path_buf(),
        ui_url: "http://127.0.0.1:1".into(),
        version: "t".into(),
        commit: "t".into(),
        compute_off: true,
        catalog: false,
        source_url: Some("http://127.0.0.1:1".into()),
        source_flavor: Some("prometheus".into()),
        resolution_ms: Some(15_000),
    };
    let app = App::open(settings, Clock::frozen(1_767_571_200_000)).unwrap();
    sources::load(&app).unwrap();
    app
}

/// A Prometheus that answers every request with its buildinfo (enough for a probe).
async fn prometheus() -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else { return };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let body = r#"{"status":"success","data":{"application":"fake","version":"1"}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
                let _ = s.shutdown().await;
            });
        }
    });
    url
}

fn spec_of(name: &str, url: &str, resolution_ms: i64) -> SourceSpec {
    spec::validate(&json!({"name": name, "url": url, "flavor": "prometheus", "resolution_ms": resolution_ms})).unwrap()
}

/// What a successful query does (`note_source`): record `raw` as `name` in `wid`.
fn record(app: &App, wid: &str, name: &str, raw: Value) {
    app.with(|con| {
        let mut m = workspaces::sources_json(con, wid)?;
        m.insert(name.into(), raw);
        con.execute(
            "UPDATE workspaces SET sources = ?1 WHERE id = ?2",
            rusqlite::params![pyjson::dumps(&Value::Object(m)), wid],
        )?;
        Ok(())
    })
    .unwrap();
}

fn states(out: &serde_json::Map<String, Value>) -> Vec<(String, String)> {
    out["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["name"].as_str().unwrap().into(), s["status"].as_str().unwrap().into()))
        .collect()
}

fn pair(name: &str, status: &str) -> (String, String) {
    (name.into(), status.into())
}

async fn switch(app: &Arc<App>, wid: &str) -> serde_json::Map<String, Value> {
    workspaces::workspace_switch(app, wid, "claude", false).await.unwrap()
}

/// Set up w1 recording `fx` (connected, then queried there) and w2 active.
async fn recorded_elsewhere(name: &str) -> (Arc<App>, String, String) {
    let app = open(&dir(name));
    let url = prometheus().await;
    let w1 = app.active();
    let fx = spec_of("fx", &url, 15_000);
    sources::source_connect(&app, fx.clone(), false, "claude")
        .await
        .unwrap();
    record(&app, &w1, "fx", fx.dump());
    let w2 = app.workspace_create("second", None, "claude").unwrap();
    let w2 = w2["workspace"]["id"].as_str().unwrap().to_string();
    assert_eq!(app.active(), w2);
    (app, w1, url)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_disconnected_recorded_source_is_restored_on_switch() {
    let (app, w1, url) = recorded_elsewhere("restored").await;
    sources::source_disconnect(&app, "fx", "claude").await.unwrap();
    assert!(app.sources.get("fx").is_none());
    let out = switch(&app, &w1).await;
    assert_eq!(states(&out), vec![pair("fx", "restored")]);
    assert_eq!(app.active(), w1);
    assert!(app.sources.get("fx").is_some());
    assert_eq!(app.sources.spec("fx"), Some(spec_of("fx", &url, 15_000)));
    // the reconnect is the system's, logged in the workspace switched to
    let actor: String = app
        .with(|con| {
            Ok(con.query_row(
                "SELECT actor FROM events WHERE workspace = ?1 AND type = 'source.connected' \
                 ORDER BY seq DESC LIMIT 1",
                [&w1],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(actor, "system");
    // persisted again: a restart keeps it
    let n: i64 = app
        .with(|con| Ok(con.query_row("SELECT COUNT(*) FROM sources WHERE name = 'fx'", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_source_with_the_recorded_spec_is_connected() {
    let (app, w1, _) = recorded_elsewhere("connected").await;
    let out = switch(&app, &w1).await;
    assert_eq!(states(&out), vec![pair("fx", "connected")]);
    // the no-op switch reports the same, without probing
    let out = switch(&app, &w1).await;
    assert_eq!(states(&out), vec![pair("fx", "connected")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_reconfigured_since_is_a_conflict_and_is_left_alone() {
    let (app, w1, url) = recorded_elsewhere("conflict").await;
    let other = spec_of("fx", &url, 60_000);
    sources::source_connect(&app, other.clone(), true, "claude")
        .await
        .unwrap();
    let out = switch(&app, &w1).await;
    let s = &out["sources"][0];
    assert_eq!(s["status"], "conflict");
    assert_eq!(
        s["hint"],
        "'fx' is attached with a different configuration; source_connect the recorded one under another name"
    );
    assert_eq!(app.sources.spec("fx"), Some(other));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreachable_or_invalid_recorded_source_fails_without_failing_the_switch() {
    let app = open(&dir("failed"));
    let w1 = app.active();
    record(&app, &w1, "gone", spec_of("gone", "http://127.0.0.1:1", 15_000).dump());
    record(&app, &w1, "bad", json!({"name": "bad", "url": "ftp://x"}));
    let w2 = app.workspace_create("second", None, "claude").unwrap();
    assert_ne!(w2["workspace"]["id"], json!(w1));
    let out = switch(&app, &w1).await;
    assert_eq!(states(&out), vec![pair("gone", "failed"), pair("bad", "failed")]);
    for s in out["sources"].as_array().unwrap() {
        assert!(!s["error"].as_str().unwrap().is_empty(), "{s}");
    }
    assert_eq!(app.active(), w1);
    assert!(app.sources.get("gone").is_none());
    assert!(app.sources.spec("gone").is_none(), "a failed restore saves nothing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_no_op_switch_reports_a_dead_recorded_source_disconnected() {
    let app = open(&dir("disconnected"));
    let url = prometheus().await;
    let w1 = app.active();
    record(&app, &w1, "fx", spec_of("fx", &url, 15_000).dump());
    let out = switch(&app, &w1).await;
    assert_eq!(states(&out), vec![pair("fx", "disconnected")]);
    assert_eq!(
        out["sources"][0]["hint"],
        "source_connect the recorded spec, or switch away and back to restore it"
    );
    assert!(app.sources.get("fx").is_none(), "a no-op switch connects nothing");
}
