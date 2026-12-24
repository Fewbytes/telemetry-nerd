//! The catalog tools against the Python daemon: the same discovery learned, then the same calls
//! (tests/fixtures/catalog_scenario.json, made by the Python implementation through its MCP
//! server). Every answer's text, every event, and every row of catalog.db must match.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use indexmap::IndexMap;
use rusqlite::Connection;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tn_app::App;
use tn_app::app::Settings;
use tn_app::clock::Clock;
use tn_model::discovery::{Discovery, MetricInfo};

const NOW: i64 = 6_000_000_000;
const FIX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/packs");

fn scenario() -> Value {
    let raw = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/catalog_scenario.json"
    ))
    .unwrap();
    serde_json::from_str(&raw).unwrap()
}

/// The discovery scenario.py builds.
fn discovery() -> Discovery {
    let mut meta: IndexMap<String, Value> = IndexMap::new();
    for f in ["play_k8s_metadata.json", "play_otel_metadata.json"] {
        let m: IndexMap<String, Value> =
            serde_json::from_str(&std::fs::read_to_string(format!("{FIX}/{f}")).unwrap()).unwrap();
        meta.extend(m);
    }
    let info = |n: &str, t: Option<&str>, h: Option<&str>, u: Option<&str>| MetricInfo {
        name: n.into(),
        metric_type: t.map(String::from),
        help: h.map(String::from),
        unit: u.map(String::from),
        ..Default::default()
    };
    let mut ms: Vec<MetricInfo> = meta
        .iter()
        .map(|(n, e)| {
            let s = |k: &str| e[0][k].as_str().filter(|s| !s.is_empty());
            info(n, s("type"), s("help"), s("unit"))
        })
        .collect();
    let hs: BTreeMap<String, String> = meta
        .keys()
        .filter_map(|n| {
            n.strip_suffix("_bucket")
                .map(|b| (b.to_string(), "classic".to_string()))
        })
        .collect();
    for i in 0..30 {
        let dag = format!("dag{i}_task{}", i % 3);
        ms.push(info(
            &format!("airflow_ti_finish_{dag}_removed"),
            Some("gauge"),
            None,
            None,
        ));
        ms.push(info(
            &format!("batch_jobs_{dag}_queue_seconds"),
            Some("gauge"),
            Some("queue wait"),
            Some("s"),
        ));
    }
    ms.push(info("app_inflight", Some("gauge"), Some("in-flight requests"), None));
    ms.push(info(
        "app_requests_total",
        Some("counter"),
        Some("requests served"),
        None,
    ));
    ms.push(info("up", None, None, None));
    Discovery {
        metrics: ms,
        label_names: vec!["job".into()],
        histograms: hs,
        cardinality: None,
        metadata_coverage: 1.0,
        caveats: vec![],
        partial: false,
        origin: tn_model::discovery::ORIGIN.into(),
        naming: "prometheus".into(),
        staleness_lookback_ms: None,
    }
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tn-mcp-catalog-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn open(dir: PathBuf) -> Arc<App> {
    let settings = Settings {
        data_dir: dir,
        ui_url: "http://x".into(),
        version: "0".into(),
        commit: "0".into(),
        compute_off: true,
        catalog: true,
        source_url: None,
        source_flavor: None,
    };
    App::open(settings, Clock::frozen(NOW)).unwrap()
}

fn text(r: &rmcp::model::CallToolResult) -> String {
    r.content[0].as_text().expect("text content").text.clone()
}

fn rows(path: &std::path::Path) -> BTreeMap<String, Vec<Vec<Value>>> {
    let con = Connection::open(path).unwrap();
    let tables: Vec<String> = con
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let mut out = BTreeMap::new();
    for t in tables {
        let n = con
            .prepare(&format!("SELECT * FROM {t} LIMIT 1"))
            .unwrap()
            .column_count();
        let order: Vec<String> = (1..=n).map(|i| i.to_string()).collect();
        let mut st = con
            .prepare(&format!("SELECT * FROM {t} ORDER BY {}", order.join(", ")))
            .unwrap();
        let got: Vec<Vec<Value>> = st
            .query_map([], |r| {
                (0..n)
                    .map(|i| {
                        Ok(match r.get_ref(i)? {
                            rusqlite::types::ValueRef::Null => Value::Null,
                            rusqlite::types::ValueRef::Integer(v) => Value::from(v),
                            rusqlite::types::ValueRef::Real(v) => Value::from(v),
                            rusqlite::types::ValueRef::Text(v) => Value::from(String::from_utf8_lossy(v).into_owned()),
                            rusqlite::types::ValueRef::Blob(_) => Value::from("<blob>"),
                        })
                    })
                    .collect()
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        out.insert(t, got);
    }
    out
}

#[test]
fn catalog_tools_answer_as_the_python_daemon_does() {
    let want = scenario();
    let dir = tmp("scenario");
    let app = open(dir.clone());
    let wid = app.active();
    app.catalog_learn(&wid, "default", &discovery(), "claude").unwrap();
    let mut bad = Vec::new();
    for (i, c) in want["calls"].as_array().unwrap().iter().enumerate() {
        let name = c["tool"].as_str().unwrap();
        let args: Map<String, Value> = c["args"].as_object().unwrap().clone();
        let r = tn_mcp::call(&app, name, args);
        let got = text(&r);
        let is_error = r.is_error.unwrap_or(false);
        if got != c["text"].as_str().unwrap() || is_error != c["is_error"].as_bool().unwrap() {
            bad.push(format!(
                "call {i} {name} {}:\n  got:  {got}\n  want: {}",
                c["args"], c["text"]
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "{} of {} calls differ:\n{}",
        bad.len(),
        want["calls"].as_array().unwrap().len(),
        bad.join("\n")
    );

    // the events, in order
    let events = app.with(|con| app.log.since(con, &wid, 0, 100_000)).unwrap();
    let got: Vec<Value> = events
        .iter()
        .map(|e| serde_json::json!({"type": e.kind, "actor": e.actor, "object_id": e.object_id, "payload": e.payload}))
        .collect();
    assert_eq!(Value::Array(got), want["events"]);

    // catalog.db, row for row (the JSON text of every value included)
    let export = dir.join("export.db");
    app.with(|con| {
        con.execute_batch(&format!("VACUUM catalog INTO '{}'", export.display()))
            .map_err(|e| tn_app::AppError::Internal(e.to_string()))
    })
    .unwrap();
    if let Ok(to) = std::env::var("TN_CATALOG_EXPORT") {
        std::fs::copy(&export, to).unwrap();
    }
    for (t, got) in rows(&export) {
        let w = &want["tables"][&t];
        assert_eq!(Value::from(got.len()), w["count"], "{t}: row count");
        if t == "catalog_claims" {
            let kept: Vec<&Vec<Value>> = got
                .iter()
                .filter(|r| {
                    let m = r[1].as_str().unwrap();
                    m.starts_with("app_") || m.starts_with("airflow_ti_finish_*") || m.starts_with("container_cpu_")
                })
                .collect();
            assert_eq!(serde_json::to_value(&kept).unwrap(), w["rows"], "{t}: rows");
        } else {
            assert_eq!(serde_json::to_value(&got).unwrap(), w["rows"], "{t}: rows");
        }
        let digest: String = Sha256::digest(serde_json::to_string(&got).unwrap().as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(Value::from(digest), w["sha256"], "{t}: digest of every row");
    }
}

/// A catalog.db the Python daemon wrote (TN_PY_CATALOG, made by scenario.py) reads as the one
/// this daemon wrote for the same calls.
#[test]
fn a_python_catalog_db_reads_as_ours() {
    let Ok(py) = std::env::var("TN_PY_CATALOG") else {
        return;
    };
    let want = scenario();
    let dir = tmp("py");
    std::fs::copy(&py, dir.join("catalog.db")).unwrap();
    let app = open(dir);
    let replay = open(tmp("replay"));
    replay
        .catalog_learn(&replay.active(), "default", &discovery(), "claude")
        .unwrap();
    for c in want["calls"].as_array().unwrap() {
        let name = c["tool"].as_str().unwrap();
        let _ = tn_mcp::call(&replay, name, c["args"].as_object().unwrap().clone());
    }
    let mut metrics: Vec<String> = replay
        .catalog_list("default", false)
        .unwrap()
        .into_iter()
        .map(|e| e.metric)
        .collect();
    metrics.sort();
    for m in &metrics {
        let args: Map<String, Value> = serde_json::from_value(serde_json::json!({"metric": m})).unwrap();
        assert_eq!(
            text(&tn_mcp::call(&app, "catalog_get", args.clone())),
            text(&tn_mcp::call(&replay, "catalog_get", args)),
            "{m}"
        );
    }
    for args in [serde_json::json!({}), serde_json::json!({"include_retracted": true})] {
        let a: Map<String, Value> = serde_json::from_value(args).unwrap();
        assert_eq!(
            text(&tn_mcp::call(&app, "catalog_relations", a.clone())),
            text(&tn_mcp::call(&replay, "catalog_relations", a))
        );
    }
    let a: Map<String, Value> = serde_json::from_value(serde_json::json!({"limit": 200})).unwrap();
    assert_eq!(
        text(&tn_mcp::call(&app, "catalog_search", a.clone())),
        text(&tn_mcp::call(&replay, "catalog_search", a))
    );
}
