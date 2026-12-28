//! Query tools: query, query_distribution, fraction_over and split_outcome (`mcp/server.py`):
//! argument handling and error mapping as the Python wrappers.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tn_app::query::{self, DistributionArgs, QueryArgs};
use tn_app::{App, AppError, pyjson};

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

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "query" => async_tool!(Query, writes query_tool),
        "query_distribution" => async_tool!(QueryDistribution, writes query_distribution_tool),
        "fraction_over" => Ported {
            scoping: crate::Scoping::Global,
            schema: schema_of::<FractionOver>,
            handler: Handler::Sync(|app, _cx, raw| {
                let a: FractionOver = args(raw)?;
                // `except (NotFound, ValueError) as e: raise ToolError(str(e))`
                query::fraction_over(app, &a.dataset, a.x, a.start.as_deref(), a.end.as_deref(), a.by_series)
                    .map_err(bare)
            }),
        },
        "split_outcome" => async_tool!(SplitOutcome, writes split_outcome_tool),
        _ => return None,
    })
}

/// `raise ToolError(str(e))` for a ValueError (and NotFound where the wrapper catches it).
fn bare(e: AppError) -> AppError {
    match e {
        AppError::Invalid(m) | AppError::NotFound(m) => AppError::Tool(m),
        other => other,
    }
}

fn auto() -> String {
    "auto".into()
}
fn default_source() -> String {
    "default".into()
}
fn now_1h() -> String {
    "now-1h".into()
}
fn now() -> String {
    "now".into()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Query {
    expr: String,
    #[serde(default)]
    start: Option<String>,
    #[serde(default)]
    end: Option<String>,
    #[serde(default = "auto")]
    step: String,
    #[serde(default = "default_source")]
    source: String,
    #[serde(default)]
    allow_nonmergeable: bool,
    #[serde(default)]
    question: Option<String>,
}

async fn query_tool(app: Arc<App>, cx: &Cx, a: Query) -> Result<Value, AppError> {
    let mut q = QueryArgs::new(&a.expr);
    q.start = a.start;
    q.end = a.end;
    q.step = a.step;
    q.source = a.source;
    q.allow_nonmergeable = a.allow_nonmergeable;
    // NotFound is not caught by the Python wrapper: it would crash the call
    let mut out = query::query(&app, cx.wid(), q).await.map_err(|e| match e {
        AppError::Invalid(m) => AppError::Tool(m),
        AppError::NotFound(m) => AppError::Internal(format!("NotFound: {m}")),
        other => other,
    })?;
    if let Some(question) = a.question {
        let q = tn_model::pytext::strip(&question).to_string();
        if !q.is_empty()
            && let Value::Object(o) = &mut out
        {
            let next = format!(
                "show(dataset={}, question={})",
                pyjson::dumps(o.get("dataset").unwrap_or(&Value::Null)),
                pyjson::dumps_unicode(&json!(q))
            );
            o.insert("question".into(), json!(q));
            o.insert("next".into(), json!(next));
        }
    }
    Ok(out)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueryDistribution {
    selector: String,
    #[serde(default)]
    by: Option<Vec<String>>,
    #[serde(default = "now_1h")]
    start: String,
    #[serde(default = "now")]
    end: String,
    #[serde(default = "auto")]
    step: String,
    #[serde(default = "default_source")]
    source: String,
}

async fn query_distribution_tool(app: Arc<App>, cx: &Cx, a: QueryDistribution) -> Result<Value, AppError> {
    let d = DistributionArgs {
        selector: a.selector,
        by: a.by.unwrap_or_default(),
        start: a.start,
        end: a.end,
        step: a.step,
        source: a.source,
        actor: "claude".into(),
    };
    query::query_distribution(&app, cx.wid(), d).await.map_err(|e| match e {
        AppError::Invalid(m) => AppError::Tool(m),
        AppError::NotFound(m) => AppError::Internal(format!("NotFound: {m}")),
        other => other,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FractionOver {
    dataset: tn_model::ids::DatasetId,
    x: f64,
    #[serde(default)]
    start: Option<String>,
    #[serde(default)]
    end: Option<String>,
    #[serde(default)]
    by_series: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitOutcome {
    dataset: tn_model::ids::DatasetId,
}

async fn split_outcome_tool(app: Arc<App>, cx: &Cx, a: SplitOutcome) -> Result<Value, AppError> {
    // `_fail(e)`: NotFound "(hint: check the id ...)", everything else "(hint: check the arguments)"
    query::split_outcome(&app, cx.wid(), &a.dataset, "claude")
        .await
        .map_err(|e| match e {
            AppError::Source(s) => AppError::Tool(format!("{} (hint: check the arguments)", s.message)),
            other => other,
        })
}
