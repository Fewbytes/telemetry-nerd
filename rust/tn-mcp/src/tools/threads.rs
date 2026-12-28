//! Annotations, replies to user threads and suggested y views (port of the `annotate`, `reply`
//! and `suggest_y_view` tools of `mcp/server.py`; set_overlays is in `compute.rs`).

use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tn_app::panel_ops;
use tn_app::time::parse_time;
use tn_app::{App, AppError};
use tn_charts::yview::YView;

use super::{args, schema_of};
use crate::{BoxFuture, Cx, Handler, Ported};

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "annotate" => Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<Annotate>,
            handler: Handler::Sync(|app, cx, raw| annotate(app, cx, args(raw)?)),
        },
        "reply" => Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<Reply>,
            handler: Handler::Sync(|app, cx, raw| {
                let a: Reply = args(raw)?;
                let m = app.reply(&cx.scope, &a.thread, &a.text, "claude")?;
                Ok(json!({"message": m["id"]}))
            }),
        },
        "suggest_y_view" => Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<SuggestYView>,
            handler: Handler::Async(|app, cx, raw| -> BoxFuture {
                Box::pin(async move { suggest_y_view(app, &cx, args(raw)?).await })
            }),
        },
        _ => return None,
    })
}

// argument structs (`//` comments only: see tools.rs)

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Annotate {
    kind: String,
    #[serde(default)]
    panel: Option<tn_model::ids::PanelId>,
    #[serde(default)]
    at: Option<String>,
    #[serde(default)]
    until: Option<String>,
    #[serde(default)]
    value: Option<f64>,
    #[serde(default)]
    value_hi: Option<f64>,
    #[serde(default)]
    label: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    thread: tn_model::ids::ThreadId,
    text: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuggestYView {
    panel: tn_model::ids::PanelId,
    mode: String,
    label: String,
    reason: String,
    #[serde(default)]
    lo: Option<f64>,
    #[serde(default)]
    hi: Option<f64>,
    #[serde(default)]
    replace: bool,
    #[serde(default)]
    baseline: Option<String>,
}

// handlers ---------------------------------------------------------------------------------

fn invalid_arguments(e: &tn_charts::ValidationError) -> AppError {
    AppError::tool(format!(
        "invalid arguments: {} (hint: fix the listed fields)",
        e.issues()
    ))
}

/// `annotate`: `at`/`until` parsed first (a ValueError), then `AnnotationIn`.
fn annotate(app: &App, cx: &Cx, a: Annotate) -> Result<Value, AppError> {
    let now = app.now_ms();
    let t = |x: &Option<String>| -> Result<Option<i64>, AppError> {
        x.as_deref()
            .map(|s| parse_time(s, now))
            .transpose()
            .map_err(AppError::from)
    };
    let (start, end) = (t(&a.at)?, t(&a.until)?);
    let data = tn_app::threads::annotation_in(&json!({
        "kind": a.kind, "panel": a.panel, "t_start_ms": start, "t_end_ms": end,
        "value": a.value, "value_hi": a.value_hi, "label": a.label,
    }))
    .map_err(|e| invalid_arguments(&e))?;
    Ok(json!({"annotation": app.annotate(cx.wid(), data, "claude")?}))
}

/// `suggest_y_view`: the view validated as Claude's, the reference fetched for an indexed
/// previous/week view, then stored. A SourceError is not caught by the Python tool (a crash).
async fn suggest_y_view(app: Arc<App>, cx: &Cx, a: SuggestYView) -> Result<Value, AppError> {
    let reason = Some(a.reason.clone()).filter(|r| !r.is_empty());
    let view = YView::model_validate(&json!({
        "mode": a.mode, "label": a.label, "reason": reason, "lo": a.lo, "hi": a.hi,
        "baseline": a.baseline, "author": "claude",
    }))
    .map_err(|e| invalid_arguments(&e))?;
    let wid = cx.home_of(&app, &a.panel, "panel").await?;
    let reference = match (a.mode.as_str(), a.baseline.as_deref()) {
        ("indexed", Some(base @ ("previous" | "week"))) => Some(
            panel_ops::ensure_reference(&app, &wid, &a.panel, base, "claude")
                .await
                .map_err(|e| match e {
                    AppError::Source(s) => AppError::Internal(format!("SourceError: {}", s.message)),
                    other => other,
                })?,
        ),
        _ => None,
    };
    let panel = a.panel.clone();
    let replace = a.replace;
    app.blocking(move |app| {
        let (saved, warnings) = panel_ops::suggest_y_view(app, &wid, &panel, &view, "claude", replace, reference)?;
        Ok(json!({"panel": panel, "view": saved.id, "warnings": warnings}))
    })
    .await
}
