//! The panel controls the UI posts (tn-app `panel_ops`): reframe, preview, rescope, y-view,
//! y-context, split-outcome, data-view, point-size, distribution, overlays, and the workspace's
//! default range. Errors as `api/app.py` maps them: `_api` routes let a `SourceError` or a
//! `ChartRejected` escape (500), the preview and rescope routes answer a `SourceError` as 400.

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use serde_json::{Map, Value, json};
use tn_app::AppError;
use tn_app::panel_ops::{self, OverlayFlags, YPick};
use tn_app::show::{ShowError, ShowResult};

use crate::{Api, ApiError, ApiResult, Params, bad, body, home_async, int_of, run, wid_of};

pub fn routes() -> Router<Api> {
    Router::new()
        .route("/api/panels/{id}/reframe", post(reframe))
        .route("/api/panels/{id}/preview", post(preview))
        .route("/api/panels/{id}/rescope", post(rescope))
        .route("/api/panels/{id}/y-view", post(y_view))
        .route("/api/panels/{id}/y-context", post(y_context))
        .route("/api/panels/{id}/split-outcome", post(split_outcome))
        .route("/api/panels/{id}/data-view", post(data_view))
        .route("/api/panels/{id}/point-size", post(point_size))
        .route("/api/panels/{id}/distribution", post(distribution))
        .route("/api/panels/{id}/overlays", post(overlays))
        .route("/api/panels/{id}/marginal", post(marginal))
        .route(
            "/api/workspace/default-range",
            get(default_range).post(set_default_range),
        )
}

type Raw = axum::body::Bytes;

/// An exception `_api` does not map: Starlette answers 500.
fn crash(e: AppError) -> ApiError {
    match e {
        AppError::Source(s) => ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("SourceError: {}", s.message)),
        other => other.into(),
    }
}

fn rejected_crash(e: ShowError) -> ApiError {
    match e {
        ShowError::Rejected(issues) => ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("ChartRejected: {}", ShowError::rejected_text(&issues)),
        ),
        ShowError::App(e) => crash(e),
    }
}

/// `raise _BadRequest(str(e), e.hint or "") from e` for a SourceError.
fn source_bad(e: AppError) -> ApiError {
    match e {
        AppError::Source(s) => bad(&s.message, s.hint.as_deref().unwrap_or("")),
        other => other.into(),
    }
}

fn shown(res: ShowResult) -> Value {
    json!({
        "panel": res.panel.to_json(),
        "issues": res.issues.iter().map(|i| i.model_dump()).collect::<Vec<_>>(),
    })
}

/// `isinstance(x, int) and not isinstance(x, bool)`
fn strict_int(v: Option<&Value>) -> Option<i64> {
    v.filter(|v| v.is_i64() || v.is_u64()).and_then(Value::as_i64)
}

async fn reframe(
    State(api): State<Api>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: Raw,
) -> ApiResult {
    let wid = home_async(&api, &q, &id, "panel").await?;
    let b = body(&headers, &raw, &[])?;
    let Some(index) = strict_int(b.get("index")) else {
        return Err(bad("index must be an integer", "pick one from y.context.reframes"));
    };
    let res = panel_ops::reframe(&api.app, &wid, &id, index, "user")
        .await
        .map_err(rejected_crash)?;
    Ok(axum::Json(shown(res)))
}

async fn preview(
    State(api): State<Api>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: Raw,
) -> ApiResult {
    let wid = home_async(&api, &q, &id, "panel").await?;
    let b = body(&headers, &raw, &[("start", "str"), ("end", "str")])?;
    let width = strict_int(b.get("width")).map_or(800, |w| w.clamp(50, 4000));
    let (start, end) = (text(&b, "start"), text(&b, "end"));
    let out = panel_ops::preview(&api.app, &wid, &id, &start, &end, "user", width)
        .await
        .map_err(source_bad)?;
    Ok(axum::Json(out))
}

async fn rescope(
    State(api): State<Api>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: Raw,
) -> ApiResult {
    let wid = home_async(&api, &q, &id, "panel").await?;
    let b = body(&headers, &raw, &[("start", "str"), ("end", "str")])?;
    let (start, end) = (text(&b, "start"), text(&b, "end"));
    let res = panel_ops::rescope(&api.app, &wid, &id, &start, &end, "user")
        .await
        .map_err(|e| match e {
            ShowError::App(e @ AppError::Source(_)) => source_bad(e),
            other => rejected_crash(other),
        })?;
    Ok(axum::Json(shown(res)))
}

fn text(b: &Map<String, Value>, k: &str) -> String {
    b.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

async fn y_view(
    State(api): State<Api>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: Raw,
) -> ApiResult {
    let wid = home_async(&api, &q, &id, "panel").await?;
    let b = body(&headers, &raw, &[])?;
    for (key, number) in [
        ("mode", false),
        ("suggestion", false),
        ("lo", true),
        ("hi", true),
        ("baseline", false),
    ] {
        let ok = match b.get(key) {
            None | Some(Value::Null) => true,
            Some(v) if number => v.is_number(),
            Some(v) => v.is_string(),
        };
        if !ok {
            return Err(bad(
                &format!("invalid field '{key}'"),
                "mode/suggestion are strings, lo/hi numbers",
            ));
        }
    }
    let s = |k: &str| b.get(k).and_then(Value::as_str).map(String::from);
    let pick = YPick {
        mode: s("mode"),
        suggestion: s("suggestion"),
        lo: b.get("lo").and_then(Value::as_f64),
        hi: b.get("hi").and_then(Value::as_f64),
        baseline: s("baseline"),
    };
    let reference = match (pick.mode.as_deref(), pick.baseline.as_deref()) {
        (Some("indexed"), Some(base @ ("previous" | "week"))) => Some(
            panel_ops::ensure_reference(&api.app, &wid, &id, base, "user")
                .await
                .map_err(crash)?,
        ),
        _ => None,
    };
    run(&api, move |app| {
        Ok(panel_ops::select_y_view(app, &wid, &id, "user", &pick, reference)?.to_json())
    })
    .await
}

async fn y_context(
    State(api): State<Api>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: Raw,
) -> ApiResult {
    let wid = home_async(&api, &q, &id, "panel").await?;
    body(&headers, &raw, &[])?;
    let out = api
        .app
        .blocking(move |app| {
            tn_app::show::y_context(app, &wid, &id, "user")?;
            Ok(app.ws(&wid, |con| tn_app::panels::get(con, &id))?.to_json())
        })
        .await
        .map_err(crash)?;
    Ok(axum::Json(out))
}

async fn split_outcome(
    State(api): State<Api>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: Raw,
) -> ApiResult {
    let wid = home_async(&api, &q, &id, "panel").await?;
    body(&headers, &raw, &[])?;
    let w = wid.clone();
    let ds = api
        .app
        .blocking(move |app| Ok(app.ws(&w, |con| tn_app::panels::get(con, &id))?.dataset()?.to_string()))
        .await?;
    let out = tn_app::query::split_outcome(&api.app, &wid, &ds, "user")
        .await
        .map_err(crash)?;
    Ok(axum::Json(out))
}

async fn data_view(
    State(api): State<Api>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: Raw,
) -> ApiResult {
    let wid = home_async(&api, &q, &id, "panel").await?;
    let b = body(&headers, &raw, &[])?;
    let Some(view) = b.get("view").and_then(Value::as_str).map(String::from) else {
        return Err(bad(
            "invalid field 'view'",
            "view is a string: overlay, filtered, removed, raw",
        ));
    };
    run(&api, move |app| {
        Ok(panel_ops::select_data_view(app, &wid, &id, &view, "user")?.to_json())
    })
    .await
}

async fn point_size(
    State(api): State<Api>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: Raw,
) -> ApiResult {
    let wid = home_async(&api, &q, &id, "panel").await?;
    let b = body(&headers, &raw, &[])?;
    let size = match b.get("size") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if ["S", "M", "L", "XL"].contains(&s.as_str()) => Some(s.clone()),
        Some(_) => {
            return Err(bad("invalid field 'size'", "size is S, M, L, XL or null (automatic)"));
        }
    };
    run(&api, move |app| {
        Ok(panel_ops::set_point_size(app, &wid, &id, size.as_deref(), "user")?.to_json())
    })
    .await
}

/// `POST /api/panels/{id}/distribution`: {panel}; ChartRejected is 422 with the issues.
async fn distribution(
    State(api): State<Api>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: Raw,
) -> ApiResult {
    let wid = home_async(&api, &q, &id, "panel").await?;
    let b = body(&headers, &raw, &[("start_ms", "int"), ("end_ms", "int")])?;
    let baseline = match b.get("baseline") {
        Some(Value::String(s)) if s == "none" => "none",
        _ => "previous",
    };
    let (start, end) = (int_of(&b["start_ms"]), int_of(&b["end_ms"]));
    match panel_ops::distribution_panel(&api.app, &wid, &id, start, end, baseline, "user").await {
        Ok(p) => Ok(axum::Json(json!({"panel": p.to_json()}))),
        Err(ShowError::Rejected(issues)) => Err(ApiError::with(
            StatusCode::UNPROCESSABLE_ENTITY,
            "chart rejected",
            json!({"issues": issues.iter().map(|i| i.model_dump()).collect::<Vec<_>>()}),
        )),
        // `except ValueError`: a compute refusal is one, 400 with its text
        Err(ShowError::App(AppError::ComputeUnavailable { message, .. })) => Err(AppError::Invalid(message).into()),
        Err(ShowError::App(e)) => Err(e.into()),
    }
}

async fn overlays(
    State(api): State<Api>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: Raw,
) -> ApiResult {
    let wid = home_async(&api, &q, &id, "panel").await?;
    let b = body(&headers, &raw, &[])?;
    let mut flags = OverlayFlags::default();
    let mut any = false;
    for (name, slot) in [
        ("normal", &mut flags.normal),
        ("limit", &mut flags.limit),
        ("ghost", &mut flags.ghost),
    ] {
        if let Some(v) = b.get(name) {
            let Some(x) = v.as_bool() else {
                return Err(bad(
                    &format!("invalid field '{name}'"),
                    &format!("'{name}' must be true or false"),
                ));
            };
            *slot = Some(x);
            any = true;
        }
    }
    if !any {
        return Err(bad("nothing to set", "give normal, limit and/or ghost as booleans"));
    }
    let out = panel_ops::set_overlays(&api.app, &wid, &id, "user", flags)
        .await
        .map_err(crash)?;
    Ok(axum::Json(out))
}

async fn default_range(State(api): State<Api>, Query(q): Query<Params>) -> ApiResult {
    run(&api, move |app| {
        Ok(json!({"default_range": panel_ops::get_default_range(app, &wid_of(app, &q))?}))
    })
    .await
}

async fn set_default_range(State(api): State<Api>, Query(q): Query<Params>, headers: HeaderMap, raw: Raw) -> ApiResult {
    let b = body(&headers, &raw, &[("default_range", "str")])?;
    let value = text(&b, "default_range");
    run(&api, move |app| {
        Ok(json!({"default_range": panel_ops::set_default_range(app, &wid_of(app, &q), &value)?}))
    })
    .await
}

/// `panel_marginal`: set (or clear, `reference: null`) the panel's marginal histogram.
async fn marginal(State(api): State<Api>, Path(id): Path<String>, Query(q): Query<Params>, raw: Raw) -> ApiResult {
    let wid = home_async(&api, &q, &id, "panel").await?;
    let b: Map<String, Value> = if raw.is_empty() {
        Map::new()
    } else {
        match serde_json::from_slice(&raw) {
            Ok(Value::Object(m)) => m,
            _ => {
                return Err(ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal Server Error",
                ));
            }
        }
    };
    let reference = match b.get("reference") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "reference must be previous, week, profile or null",
            ));
        }
    };
    let out = panel_ops::set_marginal(&api.app, &wid, &id, reference.as_deref(), "user", None).await;
    match out {
        Ok(_) => {}
        Err(AppError::NotFound(m)) => return Err(ApiError::new(StatusCode::NOT_FOUND, m)),
        Err(AppError::Source(s)) => {
            return Err(ApiError::with(
                StatusCode::BAD_REQUEST,
                s.message,
                json!({"hint": s.hint}),
            ));
        }
        Err(e @ (AppError::Invalid(_) | AppError::ComputeUnavailable { .. })) => {
            return Err(ApiError::new(StatusCode::BAD_REQUEST, e.message().to_string()));
        }
        Err(e) => return Err(e.into()),
    }
    run(&api, move |app| {
        Ok(app.ws(&wid, |con| tn_app::panels::get(con, &id))?.to_json())
    })
    .await
}
