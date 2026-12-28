//! compare_seasonal, check_littles_law (`mcp/server.py`): argument handling and error mapping as
//! the Python wrappers (`SourceError` with its hint; NotFound / ValueError as `str(e)`).

use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tn_app::compute_ops::with_cite;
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
        "compare_seasonal" => async_tool!(CompareSeasonal, writes compare_seasonal),
        "check_littles_law" => async_tool!(CheckLittlesLaw, writes check_littles_law),
        _ => return None,
    })
}

fn utc() -> String {
    "UTC".into()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompareSeasonal {
    dataset: tn_model::ids::DatasetId,
    #[serde(default)]
    cycles: Option<Vec<String>>,
    #[serde(default = "utc")]
    tz: String,
    #[serde(default)]
    exclude: Option<Vec<String>>,
    #[serde(default)]
    threshold: Option<f64>,
}

async fn compare_seasonal(app: Arc<App>, cx: &Cx, a: CompareSeasonal) -> Result<Value, AppError> {
    let out = tn_app::seasonal::compare_seasonal(
        &app,
        cx.wid(),
        &a.dataset,
        a.cycles,
        &a.tz,
        a.exclude,
        "claude",
        a.threshold,
    )
    .await?;
    Ok(with_cite(out))
}

fn default_source() -> String {
    "default".into()
}
fn now_6h() -> String {
    "now-6h".into()
}
fn now() -> String {
    "now".into()
}
fn auto() -> String {
    "auto".into()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckLittlesLaw {
    #[serde(default)]
    binding: Option<String>,
    #[serde(default)]
    arrival_rate: Option<String>,
    #[serde(default)]
    latency: Option<String>,
    #[serde(default)]
    concurrency: Option<String>,
    #[serde(default)]
    by: Option<Vec<String>>,
    #[serde(default = "now_6h")]
    start: String,
    #[serde(default = "now")]
    end: String,
    #[serde(default = "auto")]
    window: String,
    #[serde(default)]
    warmup: Option<String>,
    #[serde(default)]
    latency_unit: Option<String>,
    #[serde(default = "auto")]
    arrivals: String,
    #[serde(default)]
    matchers: Option<String>,
    #[serde(default = "default_source")]
    source: String,
    #[serde(default)]
    concurrency_source: Option<String>,
    #[serde(default)]
    detail: bool,
    #[serde(default)]
    group: Option<tn_model::ids::GroupId>,
}

async fn check_littles_law(app: Arc<App>, cx: &Cx, a: CheckLittlesLaw) -> Result<Value, AppError> {
    let args = tn_app::littles::LittlesArgs {
        source: a.source,
        binding: a.binding,
        arrival_rate: a.arrival_rate,
        latency: a.latency,
        concurrency: a.concurrency,
        concurrency_source: a.concurrency_source,
        by: a.by,
        start: a.start,
        end: a.end,
        window: a.window,
        warmup: a.warmup,
        latency_unit: a.latency_unit,
        arrivals: a.arrivals,
        matchers: a.matchers,
        actor: "claude".into(),
    };
    let out = tn_app::littles::check_littles_law(&app, cx.wid(), args).await?;
    if a.detail {
        return Ok(with_cite(out));
    }
    let res = tn_app::littles::compact(&out, a.group.as_deref())?;
    let stats = tn_app::littles::statistics(&res);
    app.blocking(move |app| tn_app::uncertainty::record_statistics(app, &stats))
        .await?;
    Ok(with_cite(res))
}
