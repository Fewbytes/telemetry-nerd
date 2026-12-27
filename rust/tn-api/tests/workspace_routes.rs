//! The workspace delete route (was test_workspace_delete.py's test_http_route; mtew): archive
//! first, confirm, then 404 on a second delete.

#[path = "../../tn-mcp/tests/scenario/mod.rs"]
mod scenario;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(router: &axum::Router, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "testserver");
    let body = match body {
        Some(b) => {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&b).unwrap())
        }
        None => Body::empty(),
    };
    let resp = router.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_is_refused_until_archived_and_confirmed_then_gone() {
    let app = scenario::open(scenario::tmp("ws-delete-route"));
    let w1 = app.active();
    let api = tn_api::Api {
        app: app.clone(),
        allowed_hosts: Arc::new(vec!["testserver".into()]),
    };
    let router = tn_api::router(api, tn_api::Ui::None);
    let (_, made) = send(&router, "POST", "/api/workspaces", Some(json!({"title": "next"}))).await;
    let w2 = made["workspace"]["id"].as_str().unwrap().to_string();
    let path = format!("/api/workspaces/{w1}/delete");
    let (st, r) = send(&router, "POST", &path, Some(json!({"confirm": w1}))).await;
    assert_eq!(st, 400);
    assert!(r["error"].as_str().unwrap().contains("archive it first"), "{r}");
    let (st, _) = send(
        &router,
        "POST",
        &format!("/api/workspaces/{w1}/update"),
        Some(json!({"archived": true})),
    )
    .await;
    assert_eq!(st, 200);
    let (st, r) = send(&router, "POST", &path, Some(json!({}))).await;
    assert_eq!(st, 400);
    assert!(r["error"].as_str().unwrap().contains("irreversible"), "{r}");
    let (st, r) = send(&router, "POST", &path, Some(json!({"confirm": w1}))).await;
    assert_eq!((st, &r["deleted"]), (200, &json!(w1)));
    let (st, _) = send(&router, "POST", &path, Some(json!({"confirm": w1}))).await;
    assert_eq!(st, 404);
    let (_, listed) = send(&router, "GET", "/api/workspaces?archived=1", None).await;
    let ids: Vec<&Value> = listed["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| &w["id"])
        .collect();
    assert_eq!(ids, [&json!(w2)], "{listed}");
}
