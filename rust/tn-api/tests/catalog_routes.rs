//! The catalog routes against the Python daemon's answers: after the MCP calls of the catalog scenario,
//! every route call of tests/fixtures/catalog_scenario.json (tn-mcp) answers the same status
//! and JSON, and leaves the same events.

#[path = "../../tn-mcp/tests/scenario/norm_ids.rs"]
mod norm_ids;
#[path = "../../tn-mcp/tests/scenario/mod.rs"]
mod scenario;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

#[tokio::test(flavor = "multi_thread")]
async fn catalog_routes_answer_as_the_python_daemon_does() {
    let want = scenario::scenario();
    let app = scenario::open(scenario::tmp("routes"));
    let a = app.clone();
    tokio::task::spawn_blocking(move || scenario::replay(&a)).await.unwrap();
    let api = tn_api::Api {
        app: app.clone(),
        allowed_hosts: Arc::new(vec!["testserver".into()]),
    };
    let router = tn_api::router(api, tn_api::Ui::None);
    let mut bad = Vec::new();
    // the user's catalog edits log in the workspace the tab shows: the scenario agent's
    let wid = tn_app::workspaces::binding(&app, tn_mcp::LOCAL_AGENT).unwrap();
    for r in want["routes"].as_array().unwrap() {
        let method = r["method"].as_str().unwrap();
        let recorded = r["path"].as_str().unwrap();
        let path = &match recorded.strip_prefix("/api/") {
            Some(rest) if method == "POST" => format!("/api/w/{wid}/{rest}"),
            _ => recorded.to_string(),
        };
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "testserver");
        let body = if r["body"].is_null() {
            Body::empty()
        } else {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&r["body"]).unwrap())
        };
        let resp = router.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = resp.status().as_u16();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let got: Value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::from(String::from_utf8_lossy(&bytes).into_owned()));
        if r["status"].as_u64() != Some(u64::from(status)) || norm_ids::value(&got) != norm_ids::value(&r["json"]) {
            bad.push(format!(
                "{method} {path}: got {status} {got}\n  want {} {}",
                r["status"], r["json"]
            ));
        }
    }
    assert!(bad.is_empty(), "{} routes differ:\n{}", bad.len(), bad.join("\n"));
    let events = app.ws(&wid, |con| app.log.since(con, &wid, 0, 100_000)).unwrap();
    let got: Vec<Value> = events
        .iter()
        .map(|e| serde_json::json!({"type": e.kind, "actor": e.actor, "object_id": e.object_id, "payload": e.payload}))
        .collect();
    assert_eq!(
        norm_ids::value(&Value::Array(got)),
        norm_ids::value(&want["route_events"])
    );
}
