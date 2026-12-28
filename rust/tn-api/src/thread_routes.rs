//! Annotations, user threads and the focus the UI posts (tn-app `threads`; `api/app.py`
//! `annotation_create`, `annotation_delete`, `thread_create`, `thread_message`, `focus`).

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use serde_json::{Value, json};
use tn_app::threads::{annotation_in, time_span};

use crate::{Api, ApiError, ApiResult, Id, Wid, bad, body, home_of, run};

pub fn routes() -> Router<Api> {
    Router::new()
        .route("/annotations", post(annotation_create))
        .route("/annotations/{id}/delete", post(annotation_delete))
        .route("/threads", post(thread_create))
        .route("/threads/{id}/messages", post(thread_message))
        .route("/focus", post(focus))
}

type Raw = axum::body::Bytes;

/// `_validated`: a body pydantic refuses is 422 with the issues.
fn invalid(issues: Value) -> ApiError {
    ApiError::with(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid request body",
        json!({"hint": "fix the listed fields; unknown fields are rejected", "issues": issues}),
    )
}

async fn annotation_create(State(api): State<Api>, Wid(wid): Wid, headers: HeaderMap, raw: Raw) -> ApiResult {
    let b = body(&headers, &raw, &[])?;
    let data = annotation_in(&Value::Object(b)).map_err(|e| invalid(e.issues_json()))?;
    run(&api, move |app| app.annotate(&wid, data, "user")).await
}

async fn annotation_delete(
    State(api): State<Api>,
    Wid(wid): Wid,
    Id(id): Id,
    headers: HeaderMap,
    raw: Raw,
) -> ApiResult {
    body(&headers, &raw, &[])?;
    run(&api, move |app| {
        app.delete_annotation(&home_of(app, &wid, &id, "annotation")?, &id, "user")
    })
    .await
}

async fn thread_create(State(api): State<Api>, Wid(wid): Wid, headers: HeaderMap, raw: Raw) -> ApiResult {
    let b = body(&headers, &raw, &[("text", "str")])?;
    let anchor = match b.get("anchor") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(bad("invalid field 'anchor'", "'anchor' must be a string")),
    };
    let selection = match b.get("selection") {
        None | Some(Value::Null) => None,
        Some(v) => Some(time_span(v).map_err(|e| invalid(e.issues_json()))?),
    };
    let text = b["text"].as_str().unwrap_or_default().to_string();
    run(&api, move |app| {
        app.ask(&wid, &text, "user", anchor.as_deref(), selection)
    })
    .await
}

async fn thread_message(State(api): State<Api>, Wid(wid): Wid, Id(id): Id, headers: HeaderMap, raw: Raw) -> ApiResult {
    let b = body(&headers, &raw, &[("text", "str")])?;
    let text = b["text"].as_str().unwrap_or_default().to_string();
    run(&api, move |app| {
        app.post_message(&home_of(app, &wid, &id, "thread")?, &id, &text, "user")
    })
    .await
}

async fn focus(State(api): State<Api>, Wid(wid): Wid, headers: HeaderMap, raw: Raw) -> ApiResult {
    let b = body(&headers, &raw, &[])?;
    let (start, end) = time_span(&Value::Object(b)).map_err(|e| invalid(e.issues_json()))?;
    run(&api, move |app| {
        app.set_focus(&wid, start, end, "user")?;
        Ok(json!({"ok": true}))
    })
    .await
}
