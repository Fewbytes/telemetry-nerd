//! analyze and operating_profile (`mcp/server.py`): the diagnostics run and the T1 operating
//! profile, both computed in the compute process. Errors map as there: a SourceError is
//! `_source_error`, NotFound / ValueError `ToolError(str(e))`.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tn_app::{App, AppError};

use super::compute::bare;
use super::{args, schema_of};
use crate::{BoxFuture, Cx, Handler, Ported};

macro_rules! async_tool {
    ($ty:ty, $f:expr) => {
        Ported {
            scoping: crate::Scoping::Global,
            schema: schema_of::<$ty>,
            handler: Handler::Async(|app, _cx, raw| -> BoxFuture {
                Box::pin(async move {
                    let a: $ty = args(raw)?;
                    $f(app, a).await.map_err(bare)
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
                    $f(app, &cx, a).await.map_err(bare)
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
                    $f(app, &cx, a).await.map_err(bare)
                })
            }),
        }
    };
}

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "analyze" => async_tool!(Analyze, writes analyze),
        "operating_profile" => async_tool!(OperatingProfile, writes operating_profile),
        _ => return None,
    })
}

async fn analyze(app: Arc<App>, cx: &Cx, a: Analyze) -> Result<Value, AppError> {
    tn_app::diagnostics::analyze_tool(
        &app,
        cx.wid(),
        &a.dataset,
        a.baseline_start,
        a.baseline_end,
        &a.baseline,
        a.baseline_cycles,
        &a.tz,
    )
    .await
}

async fn operating_profile(app: Arc<App>, cx: &Cx, a: OperatingProfile) -> Result<Value, AppError> {
    tn_app::profile_compute::operating_profile(&app, cx.wid(), &a.expr, &a.source, a.refresh).await
}

fn window() -> String {
    "window".into()
}
fn one() -> i64 {
    1
}
fn utc() -> String {
    "UTC".into()
}
fn default_source() -> String {
    "default".into()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Analyze {
    dataset: tn_model::ids::DatasetId,
    #[serde(default)]
    baseline_start: Option<String>,
    #[serde(default)]
    baseline_end: Option<String>,
    #[serde(default = "window")]
    baseline: String,
    #[serde(default = "one")]
    baseline_cycles: i64,
    #[serde(default = "utc")]
    tz: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OperatingProfile {
    expr: String,
    #[serde(default = "default_source")]
    source: String,
    #[serde(default)]
    refresh: bool,
}
