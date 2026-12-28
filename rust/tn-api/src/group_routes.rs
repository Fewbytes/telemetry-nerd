//! The panel group routes (port of `api/app.py` group_close, group_reopen, group_reframe): the
//! UI's x on a group, its undo, and a group redrawn over the selected window (a new group).

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use serde_json::Value;
use tn_app::AppError;

use crate::{Api, ApiError, ApiResult, Params, bad, body, home_of, run};

pub fn routes() -> Router<Api> {
    Router::new()
        .route("/api/groups/{id}/close", post(group_close))
        .route("/api/groups/{id}/reopen", post(group_reopen))
        .route("/api/groups/{id}/reframe", post(group_reframe))
}

type Raw = axum::body::Bytes;

async fn group_close(
    State(api): State<Api>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: Raw,
) -> ApiResult {
    body(&headers, &raw, &[])?;
    run(&api, move |app| {
        app.close_group(&home_of(app, &q, &id, "panel group")?, &id, "user")
    })
    .await
}

async fn group_reopen(
    State(api): State<Api>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: Raw,
) -> ApiResult {
    body(&headers, &raw, &[])?;
    run(&api, move |app| {
        app.reopen_group(&home_of(app, &q, &id, "panel group")?, &id, "user")
    })
    .await
}

/// `isinstance(x, int) and not isinstance(x, bool)`
fn strict_int(v: Option<&Value>) -> Option<i64> {
    v.filter(|v| v.is_i64() || v.is_u64()).and_then(Value::as_i64)
}

async fn group_reframe(
    State(api): State<Api>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: Raw,
) -> ApiResult {
    let wid = crate::home_async(&api, &q, &id, "panel group").await?;
    let b = body(&headers, &raw, &[])?;
    let (Some(start), Some(end)) = (strict_int(b.get("start_ms")), strict_int(b.get("end_ms"))) else {
        return Err(refused());
    };
    if start >= end {
        return Err(refused());
    }
    let g = tn_app::binding_show::reframe_group(&api.app, &wid, &id, start, end, "user")
        .await
        .map_err(|e| match e {
            // `_api` maps no SourceError: it escapes (500)
            AppError::Source(s) => {
                ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("SourceError: {}", s.message))
            }
            other => other.into(),
        })?;
    Ok(axum::Json(g))
}

fn refused() -> ApiError {
    bad(
        "start_ms and end_ms must be integers, start before end",
        "send the selection time range in epoch ms",
    )
}
