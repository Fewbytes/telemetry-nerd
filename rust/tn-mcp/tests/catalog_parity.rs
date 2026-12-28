//! The catalog tools against the Python daemon: the same discovery learned, then the same calls
//! (tests/fixtures/catalog_scenario.json, made by the Python implementation through its MCP
//! server). Every answer's text, every event, and every row of catalog.db must match.

#[path = "scenario/norm_ids.rs"]
mod norm_ids;
mod scenario;

use std::collections::BTreeMap;

use rusqlite::Connection;
use scenario::{discovery, open, scenario, text, tmp};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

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
    let wid = tn_app::workspaces::binding(&app, tn_mcp::LOCAL_AGENT).unwrap();
    let summary = app.catalog_learn(&wid, "default", &discovery(), "claude").unwrap();
    let learned = app.source_learn_answer("default", summary, None).unwrap();
    assert_eq!(
        tn_app::pyjson::dumps_compact(&learned),
        tn_app::pyjson::dumps_compact(&want["learned"]),
        "source_learn"
    );
    let mut bad = Vec::new();
    let (mut gi, mut wi) = (norm_ids::Ids::default(), norm_ids::Ids::default());
    for (i, c) in want["calls"].as_array().unwrap().iter().enumerate() {
        let name = c["tool"].as_str().unwrap();
        let args: Map<String, Value> = c["args"].as_object().unwrap().clone();
        let r = tn_mcp::call_sync(&app, name, args);
        let got = text(&r);
        let is_error = r.is_error.unwrap_or(false);
        if gi.text(&got) != wi.text(c["text"].as_str().unwrap()) || is_error != c["is_error"].as_bool().unwrap() {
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
    let events = app.ws(&wid, |con| app.log.since(con, &wid, 0, 100_000)).unwrap();
    let got: Vec<Value> = events
        .iter()
        .map(|e| serde_json::json!({"type": e.kind, "actor": e.actor, "object_id": e.object_id, "payload": e.payload}))
        .collect();
    assert_eq!(norm_ids::value(&Value::Array(got)), norm_ids::value(&want["events"]));

    // catalog.db, row for row (the JSON text of every value included)
    let export = dir.join("export.db");
    app.global(|con| {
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
        .catalog_learn(
            &tn_app::workspaces::binding(&replay, tn_mcp::LOCAL_AGENT).unwrap(),
            "default",
            &discovery(),
            "claude",
        )
        .unwrap();
    for c in want["calls"].as_array().unwrap() {
        let name = c["tool"].as_str().unwrap();
        let _ = tn_mcp::call_sync(&replay, name, c["args"].as_object().unwrap().clone());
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
            text(&tn_mcp::call_sync(&app, "catalog_get", args.clone())),
            text(&tn_mcp::call_sync(&replay, "catalog_get", args)),
            "{m}"
        );
    }
    for args in [serde_json::json!({}), serde_json::json!({"include_retracted": true})] {
        let a: Map<String, Value> = serde_json::from_value(args).unwrap();
        assert_eq!(
            text(&tn_mcp::call_sync(&app, "catalog_relations", a.clone())),
            text(&tn_mcp::call_sync(&replay, "catalog_relations", a))
        );
    }
    let a: Map<String, Value> = serde_json::from_value(serde_json::json!({"limit": 200})).unwrap();
    assert_eq!(
        text(&tn_mcp::call_sync(&app, "catalog_search", a.clone())),
        text(&tn_mcp::call_sync(&replay, "catalog_search", a))
    );
}
