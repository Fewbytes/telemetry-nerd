//! The catalog scenario of scratchpad scenario.py (tests/fixtures/catalog_scenario.json): its
//! discovery, and an App opened on a fresh data dir with the Python test clock.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Value};
use tn_app::App;
use tn_app::app::Settings;
use tn_app::clock::Clock;
use tn_model::discovery::{Discovery, MetricInfo};

pub const NOW: i64 = 6_000_000_000;
pub const FIX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/packs");

pub fn scenario() -> Value {
    let raw = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../tn-mcp/tests/fixtures/catalog_scenario.json"
    ))
    .unwrap();
    serde_json::from_str(&raw).unwrap()
}

/// The discovery scenario.py builds.
pub fn discovery() -> Discovery {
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

pub fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tn-mcp-catalog-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

pub fn open(dir: PathBuf) -> Arc<App> {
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

pub fn text(r: &rmcp::model::CallToolResult) -> String {
    r.content[0].as_text().expect("text content").text.clone()
}

/// Learn the discovery, then make every MCP call of the scenario (answers unchecked).
pub fn replay(app: &Arc<App>) {
    app.catalog_learn(
        &tn_app::workspaces::binding(app, tn_mcp::LOCAL_AGENT).unwrap(),
        "default",
        &discovery(),
        "claude",
    )
    .unwrap();
    for c in scenario()["calls"].as_array().unwrap() {
        let args: Map<String, Value> = c["args"].as_object().unwrap().clone();
        let _ = tn_mcp::call_sync(app, c["tool"].as_str().unwrap(), args);
    }
}
