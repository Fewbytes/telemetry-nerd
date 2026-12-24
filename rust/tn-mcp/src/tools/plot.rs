//! Inline-data tools: plot_data (line and bar kinds) and plot_csv. Not yet ported: plot_data's
//! set=, table=, heatmap, histogram_heatmap and sample kinds (they refuse as unported), and
//! table_import (keeps its seeded schema).

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tn_app::plot::{self, Asserted};
use tn_app::plot_table::{BAR_KINDS, SAMPLE_PLOT_KINDS, check_compute_opt_in};
use tn_app::{App, AppError};

use super::{args, schema_of};
use crate::{Handler, Ported};

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "plot_data" => Ported {
            schema: schema_of::<PlotData>,
            handler: Handler::Sync(|app, raw| plot_data(app, args(raw)?)),
        },
        "plot_csv" => Ported {
            schema: schema_of::<PlotCsv>,
            handler: Handler::Sync(|app, raw| plot_csv(app, args(raw)?)),
        },
        _ => return None,
    })
}

fn line() -> String {
    "line".into()
}

fn linear() -> Scale {
    Scale::Linear
}

#[derive(Deserialize, Serialize, JsonSchema, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Scale {
    Linear,
    Ratio,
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

fn data_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({"anyOf": [
        {"additionalProperties": {"items": {}, "type": "array"}, "type": "object"},
        {"items": {}, "type": "array"},
        {"type": "null"}
    ]})
}

fn intervals_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({"anyOf": [
        {"additionalProperties": {"items": {"anyOf": [{"items": {"type": "number"}, "type": "array"}, {"type": "null"}]}, "type": "array"}, "type": "object"},
        {"type": "null"}
    ]})
}

fn target_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({"anyOf": [{"const": "charts", "type": "string"}, {"type": "null"}]})
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlotData {
    question: String,
    #[serde(default)]
    series: Option<Vec<Map<String, Value>>>,
    #[serde(default)]
    #[schemars(schema_with = "data_schema")]
    data: Option<Value>,
    #[serde(default)]
    columns: Option<Vec<String>>,
    #[serde(default)]
    labels: Option<Vec<String>>,
    #[serde(default)]
    unit: Option<String>,
    #[serde(default = "line")]
    kind: String,
    #[serde(default)]
    metric_type: Option<MetricType>,
    #[serde(default)]
    bounds_lo: Option<f64>,
    #[serde(default)]
    bounds_hi: Option<f64>,
    // histogram_heatmap only (not yet ported)
    #[serde(default)]
    #[allow(dead_code)]
    bounds: Option<Vec<Option<f64>>>,
    #[serde(default)]
    #[allow(dead_code)]
    cumulative: bool,
    #[serde(default)]
    compute: Option<String>,
    #[serde(default)]
    set: Option<Vec<Map<String, Value>>>,
    #[serde(default)]
    table: Option<Map<String, Value>>,
    #[serde(default = "linear")]
    scale: Scale,
    #[serde(default)]
    #[schemars(schema_with = "intervals_schema")]
    intervals: Option<Value>,
    #[serde(default)]
    #[schemars(schema_with = "target_schema")]
    target: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlotCsv {
    question: String,
    csv: String,
    #[serde(default)]
    unit: Option<String>,
    #[serde(default = "line")]
    kind: String,
    #[serde(default)]
    metric_type: Option<MetricType>,
    #[serde(default)]
    bounds_lo: Option<f64>,
    #[serde(default)]
    bounds_hi: Option<f64>,
    #[serde(default)]
    compute: Option<String>,
    #[serde(default)]
    #[schemars(schema_with = "target_schema")]
    target: Option<String>,
}

fn unported(what: &str) -> AppError {
    AppError::NotPorted(format!(
        "plot_data {what} is not yet ported to the Rust daemon (TN_DAEMON=rust): it would not answer as the Python \
         daemon does, so it refuses (hint: unset TN_DAEMON to use the Python daemon for it)"
    ))
}

fn check_target(target: Option<&str>) -> Result<Option<&str>, AppError> {
    match target {
        None | Some("charts") => Ok(target),
        Some(t) => Err(AppError::tool(format!(
            "invalid arguments: target: Input should be 'charts' (got {}) (hint: fix the listed fields)",
            tn_app::pyjson::repr_str(t)
        ))),
    }
}

fn answer(app: &App, res: plot::ShowResult, target: Option<&str>, line: bool) -> Result<Value, AppError> {
    let mut out = json!({
        "panel": res.panel.id,
        "url": plot::panel_url(app, &res.panel.id, target),
        "warnings": res.warnings,
    });
    if line {
        out["series"] = json!(plot::stated_coverage(app, &res.panel)?);
    }
    Ok(out)
}

fn plot_data(app: &App, a: PlotData) -> Result<Value, AppError> {
    let target = check_target(a.target.as_deref())?;
    let kind = a.kind.as_str();
    if a.set.is_some() {
        if a.series.is_some() || a.data.is_some() {
            return Err(AppError::tool(
                "pass set alone: each member carries its own series or data",
            ));
        }
        return Err(unported("set="));
    }
    if a.table.is_some() {
        return Err(unported("table="));
    }
    if a.series.is_none() == a.data.is_none() {
        return Err(AppError::tool("pass exactly one of series or data"));
    }
    let needs_data = kind == "heatmap"
        || kind == "histogram_heatmap"
        || SAMPLE_PLOT_KINDS.contains(&kind)
        || BAR_KINDS.contains(&kind);
    if needs_data && a.data.is_none() {
        return Err(AppError::tool(format!(
            "kind={kind} takes data (a matrix or columns), not series"
        )));
    }
    if !BAR_KINDS.contains(&kind) && (a.scale != Scale::Linear || a.intervals.is_some()) {
        return Err(AppError::tool(format!(
            "scale and intervals apply to bar kinds only, not kind={kind}"
        )));
    }
    let asserted = Asserted {
        metric_type: a.metric_type.as_ref().map(|m| m.name().to_string()),
        bounds_lo: a.bounds_lo,
        bounds_hi: a.bounds_hi,
    };
    if !asserted.is_empty() && kind != "line" {
        return Err(AppError::tool(format!(
            "metric_type and bounds apply to kind=line only, not kind={kind}: leave them out"
        )));
    }
    let wid = plot::target_workspace(app, target)?;
    check_compute_opt_in(a.compute.as_deref())?;
    let unit = a.unit.as_deref();
    let res = if kind == "heatmap" || kind == "histogram_heatmap" || SAMPLE_PLOT_KINDS.contains(&kind) {
        return Err(unported(&format!("kind={kind}")));
    } else if BAR_KINDS.contains(&kind) {
        let intervals = match &a.intervals {
            None => None,
            Some(Value::Object(m)) => Some(m),
            Some(_) => {
                return Err(AppError::tool(
                    "intervals maps a column to one [lo, hi] or null per row",
                ));
            }
        };
        let scale = if a.scale == Scale::Ratio { "ratio" } else { "linear" };
        let data = a.data.as_ref().unwrap_or(&Value::Null);
        plot::plot_bars(
            app,
            &wid,
            &a.question,
            data,
            kind,
            a.labels.as_deref(),
            unit,
            scale,
            intervals,
        )?
    } else if let Some(data) = &a.data {
        plot::plot_table(
            app,
            &wid,
            &a.question,
            data,
            a.columns.as_deref(),
            unit,
            kind,
            &asserted,
        )?
    } else {
        plot::plot_inline(
            app,
            &wid,
            &a.question,
            a.series.as_deref().unwrap_or(&[]),
            unit,
            kind,
            &asserted,
        )?
    };
    answer(app, res, target, kind == "line")
}

fn plot_csv(app: &App, a: PlotCsv) -> Result<Value, AppError> {
    let target = check_target(a.target.as_deref())?;
    let wid = plot::target_workspace(app, target)?;
    check_compute_opt_in(a.compute.as_deref())?;
    let asserted = Asserted {
        metric_type: a.metric_type.as_ref().map(|m| m.name().to_string()),
        bounds_lo: a.bounds_lo,
        bounds_hi: a.bounds_hi,
    };
    let res = plot::plot_csv(app, &wid, &a.question, &a.csv, a.unit.as_deref(), &a.kind, &asserted)?;
    answer(app, res, target, true)
}
