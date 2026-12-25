//! catalog_context against the Python daemon: the same discovery learned, then the same calls
//! (tests/fixtures/catalog_context_scenario.json, made by the Python implementation through its
//! MCP server: code in every language it reads, dashboards, docs, dry runs and not). Every
//! answer's text, every event, and every row of catalog.db must match.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tn_app::App;
use tn_app::app::Settings;
use tn_app::clock::Clock;
use tn_model::discovery::{Discovery, MetricInfo};

const NOW: i64 = 6_000_000_000;

fn scenario() -> Value {
    let raw = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/catalog_context_scenario.json"
    ))
    .unwrap();
    serde_json::from_str(&raw).unwrap()
}

fn discovery(infos: &Value) -> Discovery {
    let s = |v: &Value| v.as_str().map(String::from);
    Discovery {
        metrics: infos
            .as_array()
            .unwrap()
            .iter()
            .map(|i| MetricInfo {
                name: i[0].as_str().unwrap().into(),
                metric_type: s(&i[1]),
                help: s(&i[2]),
                unit: s(&i[3]),
                ..Default::default()
            })
            .collect(),
        label_names: vec![],
        histograms: BTreeMap::new(),
        cardinality: None,
        metadata_coverage: 1.0,
        caveats: vec![],
        partial: false,
        origin: tn_model::discovery::ORIGIN.into(),
        naming: "prometheus".into(),
        staleness_lookback_ms: None,
    }
}

fn open(name: &str) -> (Arc<App>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("tn-mcp-context-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let settings = Settings {
        data_dir: dir.clone(),
        ui_url: "http://x".into(),
        version: "0".into(),
        commit: "0".into(),
        compute_off: true,
        catalog: true,
        source_url: None,
        source_flavor: None,
        resolution_ms: None,
    };
    (App::open(settings, Clock::frozen(NOW)).unwrap(), dir)
}

fn text(r: &rmcp::model::CallToolResult) -> String {
    r.content[0].as_text().expect("text content").text.clone()
}

fn args(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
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
fn catalog_context_answers_as_the_python_daemon_does() {
    let want = scenario();
    let (app, dir) = open("scenario");
    let wid = app.active();
    app.catalog_learn(&wid, "default", &discovery(&want["infos"]), "claude")
        .unwrap();
    let mut bad = Vec::new();
    for (i, c) in want["calls"].as_array().unwrap().iter().enumerate() {
        let name = c["tool"].as_str().unwrap();
        let r = tn_mcp::call_sync(&app, name, args(c["args"].clone()));
        let got = text(&r);
        let is_error = r.is_error.unwrap_or(false);
        if got != c["text"].as_str().unwrap() || is_error != c["is_error"].as_bool().unwrap() {
            bad.push(format!("call {i} {name}:\n  got:  {got}\n  want: {}", c["text"]));
        }
    }
    assert!(bad.is_empty(), "{} calls differ:\n{}", bad.len(), bad.join("\n"));

    let events = app.with(|con| app.log.since(con, &wid, 0, 100_000)).unwrap();
    let got: Vec<Value> = events
        .iter()
        .map(|e| json!({"type": e.kind, "actor": e.actor, "object_id": e.object_id, "payload": e.payload}))
        .collect();
    assert_eq!(Value::Array(got), want["events"]);

    let export = dir.join("export.db");
    app.with(|con| {
        con.execute_batch(&format!("VACUUM catalog INTO '{}'", export.display()))
            .map_err(|e| tn_app::AppError::Internal(e.to_string()))
    })
    .unwrap();
    for (t, got) in rows(&export) {
        let w = &want["tables"][&t];
        assert_eq!(Value::from(got.len()), w["count"], "{t}: row count");
        if t == "catalog_claims" {
            assert_eq!(serde_json::to_value(&got).unwrap(), w["rows"], "{t}: rows");
        }
        let digest: String = Sha256::digest(serde_json::to_string(&got).unwrap().as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(Value::from(digest), w["sha256"], "{t}: digest of every row");
    }
}

/// What the Python daemon answers and this one cannot reproduce refuses, as "not yet ported",
/// and writes nothing: YAML configs, Python it does not parse, findings to file.
#[test]
fn what_is_not_ported_refuses_and_writes_nothing() {
    let want = scenario();
    let (app, _dir) = open("refuse");
    let wid = app.active();
    app.catalog_learn(&wid, "default", &discovery(&want["infos"]), "claude")
        .unwrap();
    let before = app.with(|con| app.log.since(con, &wid, 0, 100_000)).unwrap().len();
    let wrong =
        "from prometheus_client import Gauge\nG = Gauge(\"http_requests_total\", \"Requests.\", namespace=\"shop\")\n";
    let cases = [
        (
            json!([{"path": "otel.yaml", "text": "processors: {}"}]),
            false,
            "YAML parser",
        ),
        (
            json!([{"path": "a.py", "text": "x"}, {"path": "relabel.YML", "text": "- a"}]),
            true,
            "YAML parser",
        ),
        (
            json!([{"path": "bad.py", "text": "def (:"}]),
            false,
            "is not valid Python",
        ),
        (
            json!([{"path": "m.py", "text": "match x:\n    case 1: pass\n"}]),
            false,
            "line 1",
        ),
        (
            json!([{"path": "d.json", "text": "{\"panels\": [], \"x\": NaN}"}]),
            false,
            "NaN",
        ),
        (
            json!([{"path": "d.json", "text": "{\"panels\": [{\"targets\": 3}]}"}]),
            false,
            "fails on",
        ),
        (
            json!([{"path": "d.json", "text": "{\"panels\": [{\"title\": 1.5, \"targets\": [{\"expr\": \"up\"}]}]}"}]),
            false,
            "title",
        ),
        (
            json!([{"path": "d.json", "text": "{\"panels\": [{\"description\": 5, \"targets\": [{\"expr\": \"shop_queue_depth\"}]}]}"}]),
            false,
            "description",
        ),
        (json!([{"path": "q.py", "text": wrong}]), false, "filing a finding"),
    ];
    for (files, dry_run, why) in cases {
        let r = tn_mcp::call_sync(
            &app,
            "catalog_context",
            args(json!({"files": files, "dry_run": dry_run})),
        );
        let t = text(&r);
        assert!(r.is_error.unwrap_or(false), "{files}: {t}");
        assert!(
            t.contains("is not yet ported to the Rust daemon (TN_DAEMON=rust)") && t.contains(why),
            "{t}"
        );
    }
    // the same disagreement as a dry run answers
    let r = tn_mcp::call_sync(
        &app,
        "catalog_context",
        args(json!({"files": [{"path": "q.py", "text": wrong}], "dry_run": true})),
    );
    assert!(!r.is_error.unwrap_or(false), "{}", text(&r));
    let after = app.with(|con| app.log.since(con, &wid, 0, 100_000)).unwrap().len();
    assert_eq!(before, after);
    let c = app.catalog_claims("default", "shop_http_requests_total").unwrap();
    assert!(c.iter().all(|c| c.origin != "context"));
}

/// What a chart of a metric draws from the catalog: limits, then thresholds (relations and a
/// `thresholds` claim), then at most two references, six lines in all.
#[test]
fn context_specs_order_and_cap_the_lines_a_chart_draws() {
    let want = scenario();
    let (app, _dir) = open("specs");
    let wid = app.active();
    app.catalog_learn(&wid, "default", &discovery(&want["infos"]), "claude")
        .unwrap();
    let m = "shop_queue_depth";
    let rel = |kind: &str, object: &str, conf: f64, params: Value| {
        app.relate(
            &wid,
            "default",
            m,
            kind,
            object,
            "user",
            "user",
            Some(conf),
            Some("said so"),
            params.as_object().unwrap().clone(),
            false,
            "catalog",
        )
        .unwrap();
    };
    rel("bounded_by", "app_queue_depth", 0.9, json!({}));
    rel(
        "threshold_by",
        "queue_size",
        0.8,
        json!({"tone": "bad", "label": "max"}),
    );
    rel("threshold_by", "build_info", 0.8, json!({}));
    for (o, c) in [("tick_total", 0.5), ("raw_go_total", 0.7), ("crlf_gauge", 0.7)] {
        rel("same_quantity", o, c, json!({}));
    }
    app.catalog_claim(
        &wid,
        "default",
        m,
        "thresholds",
        &json!([{"value": 10, "label": "SLO"}, {"value": 20, "label": "Hard", "tone": "bad"}]),
        "user",
        "user",
        None,
        None,
        None,
    )
    .unwrap();
    let got: Vec<(String, String, Option<Value>, Option<f64>)> = app
        .catalog_context_specs("default", m)
        .unwrap()
        .into_iter()
        .map(|c| (c.kind.to_string(), c.target, c.tone, c.value))
        .collect();
    let t = |k: &str, target: &str, tone: Option<&str>, v: Option<f64>| {
        (k.to_string(), target.to_string(), tone.map(|s| json!(s)), v)
    };
    assert_eq!(
        got,
        [
            t("limit", "app_queue_depth", None, None),
            t("threshold", "Hard", Some("bad"), Some(20.0)),
            t("threshold", "SLO", Some("info"), Some(10.0)),
            t("threshold", "build_info", Some("warn"), None),
            t("threshold", "queue_size", Some("bad"), None),
            t("reference", "crlf_gauge", None, None),
        ]
    );
}
