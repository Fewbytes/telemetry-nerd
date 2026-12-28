//! binding_suggest / binding_accept against the Python daemon: per world the same discovery is
//! learned and the same claims written, then the same calls must answer byte for byte
//! (tests/fixtures/catalog_bindings.json, made by the Python implementation through its MCP
//! server; ports the scenarios of tests/unit/test_binding_suggest.py).

#[path = "scenario/norm_ids.rs"]
mod norm_ids;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Map, Value};
use tn_app::App;
use tn_app::app::Settings;
use tn_app::clock::Clock;
use tn_model::discovery::{Discovery, MetricInfo};

const NOW: i64 = 6_000_000_000;

fn fixture() -> Value {
    let raw = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/catalog_bindings.json"
    ))
    .unwrap();
    serde_json::from_str(&raw).unwrap()
}

fn discovery(d: &Value) -> Discovery {
    let s = |v: &Value| v.as_str().map(String::from);
    Discovery {
        metrics: d["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| MetricInfo {
                name: m[0].as_str().unwrap().into(),
                metric_type: s(&m[1]),
                help: s(&m[2]),
                unit: s(&m[3]),
                ..Default::default()
            })
            .collect(),
        label_names: vec![],
        histograms: d["histograms"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
            .collect::<BTreeMap<_, _>>(),
        cardinality: None,
        metadata_coverage: 1.0,
        caveats: d["caveats"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_str().unwrap().to_string())
            .collect(),
        partial: false,
        origin: tn_model::discovery::ORIGIN.into(),
        naming: d["naming"].as_str().unwrap().into(),
        staleness_lookback_ms: None,
    }
}

fn open(name: &str) -> Arc<App> {
    let dir: PathBuf = std::env::temp_dir().join(format!("tn-mcp-bindings-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let settings = Settings {
        data_dir: dir,
        ui_url: "http://x".into(),
        version: "0".into(),
        commit: "0".into(),
        compute_off: true,
        catalog: true,
        source_url: None,
        source_flavor: None,
        resolution_ms: None,
    };
    App::open(settings, Clock::frozen(NOW)).unwrap()
}

#[test]
fn binding_tools_answer_as_the_python_daemon_does() {
    let want = fixture();
    let mut bad = Vec::new();
    let mut n = 0;
    for w in want["worlds"].as_array().unwrap() {
        let name = w["name"].as_str().unwrap();
        let app = open(name);
        let wid = tn_app::workspaces::binding(&app, tn_mcp::LOCAL_AGENT).unwrap();
        app.catalog_learn(&wid, "default", &discovery(&w["discovery"]), "claude")
            .unwrap();
        for c in w["claims"].as_array().unwrap() {
            let s = |i: usize| c[i].as_str().unwrap();
            app.catalog_claim(
                &wid,
                "default",
                s(0),
                s(1),
                &c[2],
                s(3),
                "claude",
                c[4].as_f64(),
                None,
                Some(s(5)),
            )
            .unwrap();
        }
        for (i, call) in w["calls"].as_array().unwrap().iter().enumerate() {
            n += 1;
            let tool = call["tool"].as_str().unwrap();
            let args: Map<String, Value> = call["args"].as_object().unwrap().clone();
            let r = tn_mcp::call_sync(&app, tool, args);
            let got = r.content[0].as_text().expect("text").text.clone();
            let is_error = r.is_error.unwrap_or(false);
            if norm_ids::text(&got) != norm_ids::text(call["text"].as_str().unwrap())
                || is_error != call["is_error"].as_bool().unwrap()
            {
                bad.push(format!(
                    "{name} call {i} {tool} {}:\n  got:  {got}\n  want: {}",
                    call["args"], call["text"]
                ));
            }
        }
    }
    assert!(bad.is_empty(), "{} of {n} calls differ:\n{}", bad.len(), bad.join("\n"));
}
