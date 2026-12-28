//! Compute routes the UI posts (`api/app.py`): compare-seasonal. Errors as the Python route:
//! NotFound 404, SourceError 400 with its hint, ValueError (compute_unavailable included) 400.

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use serde_json::{Value, json};
use tn_app::AppError;

use crate::{Api, ApiError, ApiResult, body};

pub fn routes() -> Router<Api> {
    Router::new().route("/api/compare-seasonal", post(compare_seasonal))
}

fn route_error(e: AppError) -> ApiError {
    match e {
        AppError::NotFound(m) => ApiError::new(StatusCode::NOT_FOUND, m),
        AppError::Source(s) => ApiError::with(StatusCode::BAD_REQUEST, s.message, json!({"hint": s.hint})),
        e @ (AppError::Invalid(_) | AppError::Tool(_) | AppError::ComputeUnavailable { .. }) => {
            ApiError::new(StatusCode::BAD_REQUEST, e.message().to_string())
        }
        other => other.into(),
    }
}

fn strings(v: Option<&Value>, what: &str) -> Result<Option<Vec<String>>, ApiError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) if a.iter().all(Value::is_string) => {
            Ok(Some(a.iter().filter_map(|x| x.as_str().map(String::from)).collect()))
        }
        Some(_) => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("{what} must be a list of strings"),
        )),
    }
}

async fn compare_seasonal(
    State(api): State<Api>,
    Query(q): Query<crate::Params>,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    let b = body(&headers, &raw, &[("dataset", "str")])?;
    let dataset = b["dataset"].as_str().unwrap_or_default().to_string();
    let cycles = strings(b.get("cycles"), "cycles")?;
    let exclude = strings(b.get("exclude"), "exclude")?;
    let tz = match b.get("tz") {
        None => "UTC".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err(ApiError::new(StatusCode::BAD_REQUEST, "tz must be a string")),
    };
    let threshold = match b.get("threshold") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_f64() {
            Some(x) => Some(x),
            None => return Err(ApiError::new(StatusCode::BAD_REQUEST, "threshold must be a number")),
        },
    };
    let wid = crate::wid_of(&api.app, &q);
    let out = tn_app::seasonal::compare_seasonal(&api.app, &wid, &dataset, cycles, &tz, exclude, "user", threshold)
        .await
        .map_err(route_error)?;
    Ok(axum::Json(out))
}
