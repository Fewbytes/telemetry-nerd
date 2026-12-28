//! `show`: draw a dataset as a panel (tn-app `show`); `reframe`: accept a reframing of one
//! (tn-app `panel_ops`).

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::sync::Arc;
use tn_app::show::{self, ShowArgs, ShowError};

use tn_app::{App, AppError};
use tn_charts::spec::Window;
use tn_model::time::parse_time;

use super::{args, schema_of};
use crate::{BoxFuture, Cx, Handler, Ported};

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "show" => Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<Show>,
            handler: Handler::Async(|app, cx, raw| -> BoxFuture {
                Box::pin(async move {
                    let a: Show = args(raw)?;
                    show_tool(app, &cx, a).await
                })
            }),
        },
        "reframe" => Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<Reframe>,
            handler: Handler::Async(|app, cx, raw| -> BoxFuture {
                Box::pin(async move {
                    let a: Reframe = args(raw)?;
                    reframe_tool(app, &cx, a).await
                })
            }),
        },
        _ => return None,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Reframe {
    panel: tn_model::ids::PanelId,
    index: i64,
}

/// `reframe`: `except (NotFound, ValueError, SourceError) as e: raise ToolError(str(e))`; a
/// ChartRejected is not caught (a crash).
async fn reframe_tool(app: Arc<App>, cx: &Cx, a: Reframe) -> Result<Value, AppError> {
    // R3: the new panel goes where the one it reframes is
    let wid = cx.home_of(&app, &a.panel, "panel").await?;
    let res = tn_app::panel_ops::reframe(&app, &wid, &a.panel, a.index, "claude")
        .await
        .map_err(|e| match e {
            ShowError::Rejected(issues) => {
                AppError::Internal(format!("ChartRejected: {}", ShowError::rejected_text(&issues)))
            }
            ShowError::App(AppError::Source(s)) => AppError::Tool(s.message),
            ShowError::App(e) => bare(e),
        })?;
    Ok(serde_json::json!({
        "panel": res.panel.id,
        "url": tn_app::plot::panel_url(&app, &wid, &res.panel.id),
        "reframed_from": a.panel,
        "warnings": res.issues.iter().map(|i| i.message.clone()).collect::<Vec<_>>(),
    }))
}

fn auto() -> String {
    "auto".into()
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum MetricType {
    Counter,
    Gauge,
    Histogram,
    Summary,
    Gaugehistogram,
    Info,
    Stateset,
}

impl MetricType {
    fn name(&self) -> &'static str {
        match self {
            MetricType::Counter => "counter",
            MetricType::Gauge => "gauge",
            MetricType::Histogram => "histogram",
            MetricType::Summary => "summary",
            MetricType::Gaugehistogram => "gaugehistogram",
            MetricType::Info => "info",
            MetricType::Stateset => "stateset",
        }
    }
}

fn windows_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({"anyOf": [
        {"items": {"additionalProperties": true, "type": "object"}, "type": "array"},
        {"type": "null"}
    ]})
}

fn target_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({"anyOf": [{"const": "charts", "type": "string"}, {"type": "null"}]})
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Show {
    dataset: tn_model::ids::DatasetId,
    question: String,
    #[serde(default)]
    unit: Option<String>,
    #[serde(default = "auto")]
    mark: String,
    #[serde(default)]
    #[schemars(schema_with = "windows_schema")]
    windows: Option<Vec<Map<String, Value>>>,
    #[serde(default)]
    quantiles: Option<Vec<f64>>,
    #[serde(default)]
    view: Option<String>,
    #[serde(default)]
    segment: Option<String>,
    #[serde(default)]
    overlap: Option<f64>,
    #[serde(default)]
    raw: bool,
    #[serde(default)]
    bounds_lo: Option<f64>,
    #[serde(default)]
    bounds_hi: Option<f64>,
    #[serde(default)]
    metric_type: Option<MetricType>,
    #[serde(default)]
    #[schemars(schema_with = "target_schema")]
    target: Option<String>,
    #[serde(default)]
    compute: Option<Vec<String>>,
}

/// `show`'s `except (NotFound, ValueError) as e: raise ToolError(str(e))`: the bare message.
fn bare(e: AppError) -> AppError {
    match e {
        AppError::NotFound(m) | AppError::Invalid(m) => AppError::Tool(m),
        other => other,
    }
}

async fn show_tool(app: Arc<App>, cx: &Cx, a: Show) -> Result<Value, AppError> {
    let target = match a.target.as_deref() {
        None | Some("charts") => a.target.clone(),
        Some(t) => {
            return Err(AppError::tool(format!(
                "invalid arguments: target: Input should be 'charts' (got {}) (hint: fix the listed fields)",
                tn_app::pyjson::repr_str(t)
            )));
        }
    };
    let (t, w) = (target.clone(), cx.wid().to_string());
    let wid = app
        .blocking(move |app| tn_app::plot::target_workspace(app, &w, t.as_deref()))
        .await?;
    cx.note(&wid); // R6: the answer names where the panel went
    let now = app.now_ms();
    let mut windows = vec![];
    for w in a.windows.iter().flatten() {
        let get = |k: &str| {
            w.get(k)
                .map(tn_app::pyjson::py_str)
                .ok_or_else(|| AppError::Internal(format!("KeyError: '{k}'")))
        };
        let start = parse_time(&get("start")?, now).map_err(|e| AppError::tool(e.0))?;
        let end = parse_time(&get("end")?, now).map_err(|e| AppError::tool(e.0))?;
        let label = w.get("label").map_or(String::new(), tn_app::pyjson::py_str);
        windows.push(Window::new(start, end, &label));
    }
    let sa = ShowArgs {
        unit: a.unit,
        mark: a.mark.clone(),
        windows,
        quantiles: a.quantiles,
        view: a.view,
        segment: a.segment,
        overlap: a.overlap,
        raw: a.raw,
        bounds_lo: a.bounds_lo,
        bounds_hi: a.bounds_hi,
        bounds_by: None,
        metric_type: a.metric_type.as_ref().map(|m| m.name().to_string()),
        compute: a.compute,
        ..Default::default()
    };
    let res = match show::show_auto(&app, &wid, &a.dataset, &a.question, "claude", &sa).await {
        Ok(r) => r,
        Err(ShowError::Rejected(issues)) => {
            return Err(AppError::tool(format!(
                "chart rejected: {}",
                ShowError::rejected_text(&issues)
            )));
        }
        Err(ShowError::App(e)) => return Err(bare(e)),
    };
    app.blocking(move |app| {
        let ctx = show::y_context(app, &wid, &res.panel.id, "claude")?;
        let url = tn_app::plot::panel_url(app, &wid, &res.panel.id);
        show::tool_answer(app, &res, url, ctx.as_ref(), &a.dataset, &a.mark)
    })
    .await
}
