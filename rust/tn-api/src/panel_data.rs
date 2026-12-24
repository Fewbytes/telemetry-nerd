//! `GET /api/panels/{id}/data?width=`: what the UI draws for a panel (tn-app `render`).

use std::collections::HashMap;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::get;

use crate::{Api, ApiError, ApiResult, run};

pub fn routes() -> Router<Api> {
    Router::new().route("/api/panels/{id}/data", get(panel_data))
}

/// `min(4000, max(50, int(width or "800")))`, as the Python route reads it.
fn width(q: &HashMap<String, String>) -> Result<i64, ApiError> {
    let raw = q.get("width").map_or("800", String::as_str).trim();
    let digits = raw.strip_prefix('+').unwrap_or(raw).replace('_', "");
    digits
        .parse::<i64>()
        .map(|w| w.clamp(50, 4000))
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "width must be an integer"))
}

async fn panel_data(
    State(api): State<Api>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let w = width(&q)?;
    run(&api, move |app| tn_app::render::panel_data(app, &id, w)).await
}
