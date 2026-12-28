//! The retrospective routes (port of `api/app.py` proposals_list, proposals_summary,
//! proposal_decide, lesson_refute): the Proposals view and the user's decisions.

use std::collections::{BTreeSet, HashMap};

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use tn_app::AppError;

use crate::{Api, ApiResult, Params, bad, body, opt_str, run, wid_of};

pub fn routes() -> Router<Api> {
    Router::new()
        .route("/api/proposals", get(proposals_list))
        .route("/api/proposals/summary", get(proposals_summary))
        .route("/api/proposals/{id}/decide", post(proposal_decide))
        .route("/api/lessons/{id}/refute", post(lesson_refute))
}

async fn proposals_list(State(api): State<Api>, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let status = q.get("status").filter(|s| !s.is_empty()).cloned();
    run(&api, move |app| app.proposals_listing(status.as_deref())).await
}

async fn proposals_summary(State(api): State<Api>) -> ApiResult {
    run(&api, |app| {
        let connected: BTreeSet<String> = app.sources.names().into_iter().collect();
        app.proposals_summary(Some(&connected))
    })
    .await
}

/// The user's decision on a catalog proposal (cpN) or a lesson (lsN).
async fn proposal_decide(
    State(api): State<Api>,
    Query(q): Query<Params>,
    Path(id): Path<String>,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    let b = body(&headers, &raw, &[("decision", "str")])?;
    let decision = b["decision"].as_str().unwrap_or_default().to_string();
    if decision != "approve" && decision != "reject" {
        return Err(bad("invalid decision", "'decision' is 'approve' or 'reject'"));
    }
    let comment = opt_str(&b, "comment")?.map(String::from);
    let kind = tn_model::ids::kind_of(&id);
    if kind == Some(tn_model::ids::Kind::Lesson) {
        let text = opt_str(&b, "text")?.map(String::from);
        let expires = opt_str(&b, "expires")?.map(String::from);
        return run(&api, move |app| {
            let l = app.decide_lesson(
                &wid_of(app, &q),
                &id,
                &decision,
                "user",
                text.as_deref(),
                expires.as_deref(),
                comment.as_deref(),
            )?;
            Ok(l.view(app.now_ms()))
        })
        .await;
    }
    if kind == Some(tn_model::ids::Kind::Proposal) {
        let value = b.get("value").cloned();
        return run(&api, move |app| {
            app.decide_proposal(
                &wid_of(app, &q),
                &id,
                &decision,
                "user",
                value.as_ref(),
                comment.as_deref(),
            )
        })
        .await;
    }
    Err(AppError::not_found(format!("no proposal {id}")).into())
}

async fn lesson_refute(
    State(api): State<Api>,
    Query(q): Query<Params>,
    Path(id): Path<String>,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    let b = body(&headers, &raw, &[("reason", "str")])?;
    let reason = b["reason"].as_str().unwrap_or_default().to_string();
    run(&api, move |app| {
        let l = app.refute_lesson(&wid_of(app, &q), &id, &[], &reason, "user")?;
        Ok(l.view(app.now_ms()))
    })
    .await
}
