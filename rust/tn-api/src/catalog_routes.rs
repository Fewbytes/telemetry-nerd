//! The catalog routes (port of `api/app.py` catalog_list, catalog_claim_create,
//! catalog_family_decide, catalog_family_members, catalog_metric): the catalog view and the
//! user's own edits (origin user, confidence 1).

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use serde_json::Value;
use tn_app::AppError;
use tn_catalog::browse::Browse;
use tn_catalog::pyx::repr_str;

use crate::{Api, ApiResult, Params, bad, body, int_param, run, wid_of};

pub fn routes() -> Router<Api> {
    Router::new()
        .route("/api/catalog", get(catalog_list))
        .route("/api/catalog/claims", post(catalog_claim_create))
        .route("/api/catalog/families", post(catalog_family_decide))
        .route(
            "/api/catalog/{source}/families/{template}/members",
            get(catalog_family_members),
        )
        .route("/api/catalog/{source}/{metric}", get(catalog_metric))
}

fn nonempty(q: &Params, k: &str) -> Option<String> {
    q.get(k).filter(|v| !v.is_empty()).cloned()
}

async fn catalog_list(State(api): State<Api>, Query(q): Query<Params>) -> ApiResult {
    let Some(source) = nonempty(&q, "source") else {
        return Err(bad(
            "missing parameter 'source'",
            "pass ?source=<name> (see /api/sources)",
        ));
    };
    let flag = |k: &str| {
        matches!(
            q.get(k).map(|v| v.to_lowercase()).as_deref(),
            Some("1" | "true" | "yes")
        )
    };
    let reviewed = match q.get("reviewed").map(String::as_str) {
        None | Some("") => None,
        Some("yes") => Some(true),
        Some("no") => Some(false),
        Some(_) => return Err(bad("invalid parameter 'reviewed'", "use reviewed=yes or reviewed=no")),
    };
    let max_confidence = match nonempty(&q, "max_confidence") {
        None => None,
        Some(raw) => Some(
            raw.trim()
                .parse::<f64>()
                .map_err(|_| bad("invalid parameter 'max_confidence'", "give a number in 0..1"))?,
        ),
    };
    let b = Browse {
        q: nonempty(&q, "q"),
        prefix: nonempty(&q, "prefix"),
        origin: nonempty(&q, "origin"),
        max_confidence,
        conflicts: flag("conflicts"),
        findings: flag("findings"),
        reviewed,
        removed: flag("removed"),
        members: flag("members"),
        family: nonempty(&q, "family"),
        sort: q.get("sort").cloned().unwrap_or_else(|| "name".into()),
        offset: int_param(&q, "offset", 0)?.max(0),
        limit: int_param(&q, "limit", 50)?,
    };
    run(&api, move |app| app.catalog_browse(&source, &b)).await
}

async fn catalog_family_members(
    State(api): State<Api>,
    Path((source, template)): Path<(String, String)>,
    Query(q): Query<Params>,
) -> ApiResult {
    let offset = int_param(&q, "offset", 0)?.max(0);
    let limit = int_param(&q, "limit", 50)?;
    run(&api, move |app| app.family_members(&source, &template, offset, limit)).await
}

async fn catalog_family_decide(
    State(api): State<Api>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    let b = body(
        &headers,
        &raw,
        &[("source", "str"), ("template", "str"), ("action", "str")],
    )?;
    let s = |k: &str| b[k].as_str().unwrap_or_default().to_string();
    let (source, template, action) = (s("source"), s("template"), s("action"));
    // body.get("basis"): any JSON value Python passes on; only a string is a basis
    let basis = b.get("basis").and_then(Value::as_str).map(String::from);
    run(&api, move |app| {
        app.catalog_family_decide(
            &wid_of(app, &q),
            &source,
            &template,
            &action,
            "user",
            "user",
            basis.as_deref(),
        )
    })
    .await
}

async fn catalog_metric(State(api): State<Api>, Path((source, metric)): Path<(String, String)>) -> ApiResult {
    run(&api, move |app| app.metric_section(&source, &metric)).await
}

async fn catalog_claim_create(
    State(api): State<Api>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    let b = body(
        &headers,
        &raw,
        &[("source", "str"), ("metric", "str"), ("field", "str")],
    )?;
    let Some(value) = b.get("value").cloned() else {
        return Err(bad("missing field 'value'", "send the value to record"));
    };
    let s = |k: &str| b[k].as_str().unwrap_or_default().to_string();
    let (source, metric, field) = (s("source"), s("metric"), s("field"));
    run(&api, move |app| {
        if !app.catalog_has_metric(&source, &metric)? {
            return Err(AppError::not_found(format!(
                "unknown metric {} on {}",
                repr_str(&metric),
                repr_str(&source)
            )));
        }
        let claim = app.catalog_claim(
            &wid_of(app, &q),
            &source,
            &metric,
            &field,
            &value,
            "user",
            "user",
            None,
            None,
            None,
        )?;
        Ok(claim.to_json())
    })
    .await
}
