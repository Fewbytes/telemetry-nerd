//! The workspace routes (was test_workspace_delete.py's test_http_route; mtew): delete needs a
//! closed workspace and a confirm, then 404 on a second delete; close and reopen; routes under
//! `/api/w/{wid}` act in `{wid}`, and an object route refuses an object of another workspace
//! (409 WrongWorkspace, naming the object's) or of none (404).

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
    let w1 = first(&app);
    let router = router(&app);
    let (_, made) = send(&router, "POST", "/api/workspaces", Some(json!({"title": "next"}))).await;
    let w2 = made["workspace"]["id"].as_str().unwrap().to_string();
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

/// The investigation a fresh data dir starts with.
fn first(app: &Arc<tn_app::App>) -> String {
    tn_app::workspaces::binding(app, "test-agent").unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn close_then_reopen() {
    let app = scenario::open(scenario::tmp("ws-close-route"));
    let w1 = first(&app);
    let router = router(&app);
    let (st, r) = send(&router, "POST", &format!("/api/workspaces/{w1}/close"), Some(json!({}))).await;
    assert_eq!((st, &r["closed"]), (200, &json!(true)), "{r}");
    assert!(r.get("archived").is_none(), "no archived alias: {r}");
    let (_, listed) = send(&router, "GET", "/api/workspaces", None).await;
    assert!(
        listed["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .all(|w| w["id"] != json!(w1)),
        "{listed}"
    );
    // viewing a closed workspace never reopens it; it is read-only
    let (st, r) = send(&router, "GET", &format!("/api/w/{w1}/snapshot"), None).await;
    assert_eq!((st, &r["workspace"]["closed"]), (200, &json!(true)), "{r}");
    let threads = format!("/api/w/{w1}/threads");
    let (st, r) = send(&router, "POST", &threads, Some(json!({"text": "why?"}))).await;
    assert_eq!(st, 400, "a closed workspace is read-only: {r}");
    let (st, r) = send(
        &router,
        "POST",
        &format!("/api/workspaces/{w1}/reopen"),
        Some(json!({})),
    )
    .await;
    assert_eq!((st, &r["closed"]), (200, &json!(false)), "{r}");
    let (st, _) = send(&router, "POST", &threads, Some(json!({"text": "why?"}))).await;
    assert_eq!(st, 200);
    // the phase 2 routes are gone
    for (m, p) in [
        ("POST", format!("/api/workspaces/{w1}/open")),
        ("GET", "/api/workspace".into()),
        ("POST", "/api/threads".into()),
    ] {
        let (st, _) = send(&router, m, &p, Some(json!({}))).await;
        assert!(st == 404 || st == 405, "{m} {p}: {st}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_object_route_checks_the_object_is_in_the_workspace() {
    let app = scenario::open(scenario::tmp("ws-object-route"));
    let w1 = first(&app);
    let router = router(&app);
    let (_, t) = send(
        &router,
        "POST",
        &format!("/api/w/{w1}/threads"),
        Some(json!({"text": "first"})),
    )
    .await;
    let tid = t["id"].as_str().unwrap().to_string();
    let (_, made) = send(&router, "POST", "/api/workspaces", Some(json!({"title": "next"}))).await;
    let w2 = made["workspace"]["id"].as_str().unwrap().to_string();
    let (st, m) = send(
        &router,
        "POST",
        &format!("/api/w/{w1}/threads/{tid}/messages"),
        Some(json!({"text": "more"})),
    )
    .await;
    assert_eq!(st, 200, "{m}");
    let mid = m["id"].as_str().unwrap().to_string();
    assert_eq!(
        tn_app::scope::locate(&app, &mid, None).unwrap().as_deref(),
        Some(w1.as_str())
    );
    // a tab on w2 acting on w1's thread is WrongWorkspace (409), naming w1, and writes nothing
    let (st, r) = send(
        &router,
        "POST",
        &format!("/api/w/{w2}/threads/{tid}/messages"),
        Some(json!({"text": "x"})),
    )
    .await;
    assert_eq!(st, 409, "{r}");
    assert_eq!(r["workspace_id"], json!(w1), "{r}");
    assert!(r["error"].as_str().unwrap().contains(&w1), "{r}");
    let (_, snap) = send(&router, "GET", &format!("/api/w/{w1}/snapshot"), None).await;
    assert_eq!(snap["threads"][0]["messages"].as_array().unwrap().len(), 2, "{snap}");
    // the locate route says where it is; an unknown object or workspace is 404
    let (st, r) = send(&router, "GET", &format!("/api/objects/{tid}"), None).await;
    assert_eq!((st, &r["workspace_id"]), (200, &json!(w1)), "{r}");
    let (st, _) = send(&router, "GET", "/api/objects/t_zzzzzzzzzzzzzzzz", None).await;
    assert_eq!(st, 404);
    let (st, _) = send(&router, "GET", "/api/w/w_zzzzzzzzzzzzzzzz/snapshot", None).await;
    assert_eq!(st, 404);
    let (st, _) = send(&router, "GET", "/api/w/nonsense/snapshot", None).await;
    assert_eq!(st, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_snapshot_names_its_workspace_and_seq() {
    let app = scenario::open(scenario::tmp("ws-snapshot-route"));
    let w1 = first(&app);
    let router = router(&app);
    send(
        &router,
        "POST",
        &format!("/api/w/{w1}/threads"),
        Some(json!({"text": "q"})),
    )
    .await;
    let (st, snap) = send(&router, "GET", &format!("/api/w/{w1}/snapshot"), None).await;
    assert_eq!(st, 200, "{snap}");
    assert_eq!(
        (&snap["workspace_id"], &snap["workspace"]["id"]),
        (&json!(w1), &json!(w1))
    );
    let head = app.ws(&w1, |con| app.log.last_seq(con)).unwrap();
    assert_eq!(snap["seq"], json!(head));
    assert_eq!(
        snap["threads"][0]["workspace_id"],
        json!(w1),
        "objects are stamped: {snap}"
    );
    assert!(snap.get("last_seq").is_none() && snap["workspace"].get("archived").is_none());
}
