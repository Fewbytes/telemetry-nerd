//! Tools that run in the compute process (`mcp/server.py`): spectrum, fleet, filter. The
//! wrappers' error mapping is the Python one: `except (NotFound, ValueError) as e: raise
//! ToolError(str(e))`; compute_unavailable is the structured refusal (`call` renders it).

use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use tn_app::compute_ops::with_cite;
use tn_app::{App, AppError};

use super::{args, schema_of};
use crate::{BoxFuture, Cx, Handler, Ported};

/// An async tool whose errors map as `_fail` (the default `tool_text`).
macro_rules! async_tool {
    ($ty:ty, $f:expr) => {
        Ported {
            scoping: crate::Scoping::Global,
            schema: schema_of::<$ty>,
            handler: Handler::Async(|app, _cx, raw| -> BoxFuture {
                Box::pin(async move {
                    let a: $ty = args(raw)?;
                    $f(app, a).await
                })
            }),
        }
    };
    ($ty:ty, reads $f:expr) => {
        Ported {
            scoping: crate::Scoping::Reads,
            schema: schema_of::<$ty>,
            handler: Handler::Async(|app, cx, raw| -> BoxFuture {
                Box::pin(async move {
                    let a: $ty = args(raw)?;
                    $f(app, &cx, a).await
                })
            }),
        }
    };
    ($ty:ty, writes $f:expr) => {
        Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<$ty>,
            handler: Handler::Async(|app, cx, raw| -> BoxFuture {
                Box::pin(async move {
                    let a: $ty = args(raw)?;
                    $f(app, &cx, a).await
                })
            }),
        }
    };
}

macro_rules! sync_tool {
    ($ty:ty, $f:expr) => {
        Ported {
            scoping: crate::Scoping::Global,
            schema: schema_of::<$ty>,
            handler: Handler::Sync(|app, _cx, raw| {
                let a: $ty = args(raw)?;
                $f(app, a).map_err(bare)
            }),
        }
    };
    ($ty:ty, reads $f:expr) => {
        Ported {
            scoping: crate::Scoping::Reads,
            schema: schema_of::<$ty>,
            handler: Handler::Sync(|app, cx, raw| {
                let a: $ty = args(raw)?;
                $f(app, cx, a).map_err(bare)
            }),
        }
    };
    ($ty:ty, writes $f:expr) => {
        Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<$ty>,
            handler: Handler::Sync(|app, cx, raw| {
                let a: $ty = args(raw)?;
                $f(app, cx, a).map_err(bare)
            }),
        }
    };
}

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "spectrum" => sync_tool!(Spectrum, |app: &App, a: Spectrum| app.spectrum(
            &a.dataset,
            a.top,
            a.min_period.as_deref(),
            a.max_period.as_deref()
        )),
        "fleet" => sync_tool!(Fleet, |app: &App, a: Fleet| app
            .fleet(&a.dataset, a.by, &a.scale, &a.normalise, a.band_window)
            .map(with_cite)),
        "filter" => Ported {
            // the Python function is `filter_tool` (registered as "filter"): pydantic titles
            // the arguments model after the function
            schema: |_| schema_of::<Filter>("filter_tool"),
            ..sync_tool!(Filter, writes |app: &App, cx: &Cx, a: Filter| app.filter(
                cx.wid(),
                &a.dataset,
                &a.kind,
                &a.period,
                &a.reason,
                a.period_hi.as_deref(),
                "claude"
            ))
        },
        "set_overlays" => async_tool!(SetOverlays, writes set_overlays),
        "show_marginal" => async_tool!(ShowMarginal, writes show_marginal),
        _ => return None,
    })
}

async fn set_overlays(app: Arc<App>, cx: &Cx, a: SetOverlays) -> Result<serde_json::Value, AppError> {
    let wid = cx.home_of(&app, &a.panel, "panel").await?;
    let flags = tn_app::panel_ops::OverlayFlags {
        normal: a.normal,
        limit: a.limit,
        ghost: a.ghost,
    };
    tn_app::panel_ops::set_overlays(&app, &wid, &a.panel, "claude", flags).await
}

async fn show_marginal(app: Arc<App>, cx: &Cx, a: ShowMarginal) -> Result<serde_json::Value, AppError> {
    let wid = cx.home_of(&app, &a.panel, "panel").await?;
    let reference = (!a.off).then_some(a.reference.as_str());
    let reason = Some(a.reason.as_str()).filter(|r| !r.is_empty());
    tn_app::panel_ops::set_marginal(&app, &wid, &a.panel, reference, "claude", reason).await
}

/// `raise ToolError(str(e))` for a NotFound or ValueError.
pub fn bare(e: AppError) -> AppError {
    match e {
        AppError::Invalid(m) | AppError::NotFound(m) => AppError::Tool(m),
        other => other,
    }
}

fn three() -> i64 {
    3
}
fn auto() -> String {
    "auto".into()
}
fn none() -> String {
    "none".into()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Spectrum {
    dataset: tn_model::ids::DatasetId,
    #[serde(default = "three")]
    top: i64,
    #[serde(default)]
    min_period: Option<String>,
    #[serde(default)]
    max_period: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Fleet {
    dataset: tn_model::ids::DatasetId,
    #[serde(default)]
    by: Option<Vec<String>>,
    #[serde(default = "auto")]
    scale: String,
    #[serde(default = "none")]
    normalise: String,
    #[serde(default)]
    band_window: Option<i64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    dataset: tn_model::ids::DatasetId,
    kind: String,
    period: String,
    reason: String,
    #[serde(default)]
    period_hi: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetOverlays {
    panel: tn_model::ids::PanelId,
    #[serde(default)]
    normal: Option<bool>,
    #[serde(default)]
    limit: Option<bool>,
    #[serde(default)]
    ghost: Option<bool>,
}

fn previous() -> String {
    "previous".into()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShowMarginal {
    panel: tn_model::ids::PanelId,
    #[serde(default = "previous")]
    reference: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    off: bool,
}
