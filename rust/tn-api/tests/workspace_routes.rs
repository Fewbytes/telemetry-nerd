//! The workspace routes (was test_workspace_delete.py's test_http_route; mtew): delete needs a
//! closed workspace and a confirm, then 404 on a second delete; close and reopen (and the phase 2
//! `archived` alias of the UI); object routes act in the object's own workspace and refuse a
//! `?workspace=` that does not hold it.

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

fn router(app: &Arc<tn_app::App>) -> axum::Router {
    let api = tn_api::Api {
        app: app.clone(),
        allowed_hosts: Arc::new(vec!["testserver".into()]),
    };
    tn_api::router(api, tn_api::Ui::None)
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_is_refused_until_closed_and_confirmed_then_gone() {
    let app = scenario::open(scenario::tmp("ws-delete-route"));
    let w1 = app.ui_view();
    let router = router(&app);
    let (_, made) = send(&router, "POST", "/api/workspaces", Some(json!({"title": "next"}))).await;
    let w2 = made["workspace"]["id"].as_str().unwrap().to_string();
    assert_eq!(app.ui_view(), w2, "the UI shows what it created");
    let path = format!("/api/workspaces/{w1}/delete");
    let (st, r) = send(&router, "POST", &path, Some(json!({"confirm": w1}))).await;
    assert_eq!(st, 400);
    assert!(r["error"].as_str().unwrap().contains("close it first"), "{r}");
    let (st, r) = send(&router, "POST", &format!("/api/workspaces/{w1}/close"), Some(json!({}))).await;
    assert_eq!((st, &r["closed"]), (200, &json!(true)), "{r}");
    let (st, r) = send(&router, "POST", &path, Some(json!({}))).await;
    assert_eq!(st, 400);
    assert!(r["error"].as_str().unwrap().contains("irreversible"), "{r}");
    let (st, r) = send(&router, "POST", &path, Some(json!({"confirm": w1}))).await;
    assert_eq!((st, &r["deleted"]), (200, &json!(w1)));
    let (st, _) = send(&router, "POST", &path, Some(json!({"confirm": w1}))).await;
    assert_eq!(st, 404);
    let (_, listed) = send(&router, "GET", "/api/workspaces?closed=1", None).await;
    let ids: Vec<&Value> = listed["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| &w["id"])
        .collect();
    assert_eq!(ids, [&json!(w2)], "{listed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn close_reopen_and_the_archived_alias() {
    let app = scenario::open(scenario::tmp("ws-close-route"));
    let w1 = app.ui_view();
    let router = router(&app);
    let upd = format!("/api/workspaces/{w1}/update");
    let (st, r) = send(&router, "POST", &upd, Some(json!({"archived": true}))).await;
    assert_eq!(
        (st, &r["closed"], &r["archived"]),
        (200, &json!(true), &json!(true)),
        "{r}"
    );
    let (_, listed) = send(&router, "GET", "/api/workspaces", None).await;
    assert!(
        listed["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .all(|w| w["id"] != json!(w1)),
        "{listed}"
    );
    // viewing a closed workspace never reopens it
    let (st, r) = send(&router, "POST", &format!("/api/workspaces/{w1}/open"), Some(json!({}))).await;
    assert_eq!((st, &r["workspace"]["archived"]), (200, &json!(true)), "{r}");
    let (st, r) = send(&router, "POST", "/api/threads", Some(json!({"text": "why?"}))).await;
    assert_eq!(st, 400, "a closed workspace is read-only: {r}");
    let (st, r) = send(
        &router,
        "POST",
        &format!("/api/workspaces/{w1}/reopen"),
        Some(json!({})),
    )
    .await;
    assert_eq!((st, &r["closed"]), (200, &json!(false)), "{r}");
    let (st, _) = send(&router, "POST", "/api/threads", Some(json!({"text": "why?"}))).await;
    assert_eq!(st, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_object_route_acts_in_the_objects_workspace() {
    let app = scenario::open(scenario::tmp("ws-object-route"));
    let w1 = app.ui_view();
    let router = router(&app);
    let (_, t) = send(&router, "POST", "/api/threads", Some(json!({"text": "first"}))).await;
    let tid = t["id"].as_str().unwrap().to_string();
    let (_, made) = send(&router, "POST", "/api/workspaces", Some(json!({"title": "next"}))).await;
    let w2 = made["workspace"]["id"].as_str().unwrap().to_string();
    // the UI now shows w2; a message on w1's thread joins w1
    let (st, m) = send(
        &router,
        "POST",
        &format!("/api/threads/{tid}/messages"),
        Some(json!({"text": "more"})),
    )
    .await;
    assert_eq!(st, 200, "{m}");
    let mid = m["id"].as_str().unwrap().to_string();
    assert_eq!(
        tn_app::scope::locate(&app, &mid, None).unwrap().as_deref(),
        Some(w1.as_str())
    );
    // an explicit workspace that does not hold it is WrongWorkspace (409)
    let (st, r) = send(
        &router,
        "POST",
        &format!("/api/threads/{tid}/messages?workspace={w2}"),
        Some(json!({"text": "x"})),
    )
    .await;
    assert_eq!(st, 409, "{r}");
    assert!(r["error"].as_str().unwrap().contains(&w1), "{r}");
}
