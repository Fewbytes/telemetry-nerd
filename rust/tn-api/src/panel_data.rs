//! Panel routes: `GET /api/panels/{id}/data?width=&compute=&marginal=` (tn-app `render`),
//! `GET /api/panels/{id}/card` (tn-app `card`) and `POST /api/show` (tn-app `show`).

use std::collections::HashMap;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use serde_json::{Value, json};
use tn_app::AppError;
use tn_app::show::{self, ShowArgs, ShowError};

use crate::{Api, ApiError, ApiResult, Params, body, run, wid_of};

pub fn routes() -> Router<Api> {
    Router::new()
        .route("/api/panels/{id}/data", get(panel_data))
        .route("/api/panels/{id}/card", get(panel_card))
        .route("/api/show", post(show_route))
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
    let marginal = q.get("marginal").map(String::as_str) != Some("0");
    let compute: Option<Vec<String>> = q.get("compute").map(|c| c.split(',').map(String::from).collect());
    run(&api, move |app| {
        let features = show::parse_features(compute.as_deref())?;
        let wid = crate::home_of(app, &q, &id, "panel")?;
        tn_app::render::panel_data_with(app, &wid, &id, w, marginal, features.as_deref())
    })
    .await
}

async fn panel_card(State(api): State<Api>, Path(id): Path<String>, Query(q): Query<crate::Params>) -> ApiResult {
    let wid = crate::home_async(&api, &q, &id, "panel").await?;
    Ok(axum::Json(tn_app::card::panel_card(&api.app, wid, id).await?))
}

fn number(b: &serde_json::Map<String, Value>, k: &str) -> Result<Option<f64>, ApiError> {
    match b.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => Ok(n.as_f64()),
        Some(_) => Err(ApiError::new(StatusCode::BAD_REQUEST, format!("{k} must be a number"))),
    }
}

/// `POST /api/show`: {panel, issues, reused}; ChartRejected is 422 with the issues.
async fn show_route(
    State(api): State<Api>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    let b = body(&headers, &raw, &[("dataset", "str"), ("question", "str")])?;
    let unit = match b.get("unit") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(ApiError::with(
                StatusCode::BAD_REQUEST,
                "unit must be a string",
                json!({"hint": "e.g. \"s\", \"B\", \"req/s\""}),
            ));
        }
    };
    let bounds_lo = number(&b, "bounds_lo")?;
    let bounds_hi = number(&b, "bounds_hi")?;
    let mark = match b.get("mark") {
        None => "auto".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => {
            return Err(ApiError::with(
                StatusCode::BAD_REQUEST,
                "mark must be a string",
                json!({"hint": "e.g. \"auto\", \"spectrum\", \"seasonal\", \"fleet\""}),
            ));
        }
    };
    let compute = match b.get("compute") {
        None | Some(Value::Null) => None,
        Some(Value::Array(xs)) if xs.iter().all(Value::is_string) => Some(
            xs.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect::<Vec<_>>(),
        ),
        Some(_) => {
            return Err(ApiError::with(
                StatusCode::BAD_REQUEST,
                "compute must be a list of feature names",
                json!({"hint": "e.g. [\"normal\"]"}),
            ));
        }
    };
    let dataset = b["dataset"].as_str().unwrap_or_default().to_string();
    let question = b["question"].as_str().unwrap_or_default().to_string();
    let args = ShowArgs {
        unit,
        mark,
        raw: b.get("raw") == Some(&Value::Bool(true)),
        bounds_lo,
        bounds_hi,
        compute,
        ..Default::default()
    };
    let app = api.app.clone();
    let wid = wid_of(&app, &q);
    let res = match show::show_auto(&app, &wid, &dataset, &question, "user", &args).await {
        Ok(r) => r,
        Err(ShowError::Rejected(issues)) => {
            return Err(ApiError::with(
                StatusCode::UNPROCESSABLE_ENTITY,
                "chart rejected",
                json!({"issues": issues.iter().map(|i| i.model_dump()).collect::<Vec<_>>()}),
            ));
        }
        // a compute refusal is a ValueError here: 400 with its text
        Err(ShowError::App(AppError::ComputeUnavailable { message, .. })) => {
            return Err(AppError::Invalid(message).into());
        }
        Err(ShowError::App(e)) => return Err(e.into()),
    };
    run(&api, move |app| {
        show::y_context(app, &wid, &res.panel.id, "user")?;
        let panel = app.ws(&wid, |con| tn_app::panels::get(con, &res.panel.id))?;
        Ok(json!({
            "panel": panel.to_json(),
            "issues": res.issues.iter().map(|i| i.model_dump()).collect::<Vec<_>>(),
            "reused": res.reused,
        }))
    })
    .await
}
