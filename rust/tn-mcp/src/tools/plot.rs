//! Inline-data tools: plot_data (every kind and form: series, data, set=, table=), plot_csv and
//! table_import.

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tn_app::plot::{self, Asserted};
use tn_app::plot_table::{BAR_KINDS, SAMPLE_PLOT_KINDS, check_compute_opt_in};
use tn_app::{App, AppError};

use super::{args, schema_of};
use crate::{Cx, Handler, Ported};

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "plot_data" => Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<PlotData>,
            handler: Handler::Sync(|app, cx, raw| plot_data(app, cx, args(raw)?)),
        },
        "plot_csv" => Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<PlotCsv>,
            handler: Handler::Sync(|app, cx, raw| plot_csv(app, cx, args(raw)?)),
        },
        "table_import" => Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<TableImport>,
            handler: Handler::Sync(|app, cx, raw| table_import(app, cx, args(raw)?)),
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
    // histogram_heatmap only
    #[serde(default)]
    bounds: Option<Vec<Option<f64>>>,
    #[serde(default)]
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

/// `except (ChartRejected, ValueError) as e: raise ToolError(str(e))`: no hint.
fn bare(e: AppError) -> AppError {
    match e {
        AppError::Invalid(m) => AppError::Tool(m),
        other => other,
    }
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

fn answer(app: &App, wid: &str, res: plot::ShowResult, line: bool) -> Result<Value, AppError> {
    let mut out = json!({
        "panel": res.panel.id,
        "url": plot::panel_url(app, wid, &res.panel.id),
        "warnings": res.warnings,
    });
    if line {
        out["series"] = json!(plot::stated_coverage(app, &res.panel)?);
    }
    Ok(out)
}

fn plot_data(app: &App, cx: &Cx, a: PlotData) -> Result<Value, AppError> {
    let target = check_target(a.target.as_deref())?;
    let kind = a.kind.as_str();
    if let Some(set) = &a.set {
        if a.series.is_some() || a.data.is_some() {
            return Err(AppError::tool(
                "pass set alone: each member carries its own series or data",
            ));
        }
        let wid = plot::target_workspace(app, cx.wid(), target)?;
        check_compute_opt_in(a.compute.as_deref())?;
        let group = tn_app::metric_set::plot_metric_set(app, &wid, &a.question, set).map_err(bare)?;
        let url = app.link(&wid, group["id"].as_str().unwrap_or_default());
        return Ok(tn_app::metric_set::group_summary(&group, &url));
    }
    let mut data = a.data.clone();
    let mut labels = a.labels.clone();
    let mut intervals = a.intervals.clone();
    let mut drawn_from: Option<String> = None;
    if let Some(table) = &a.table {
        if a.series.is_some() || a.data.is_some() || a.labels.is_some() || a.intervals.is_some() {
            return Err(AppError::tool(
                "pass table alone: data, labels and intervals come from it",
            ));
        }
        if kind == "line" || kind == "histogram_heatmap" {
            return Err(AppError::tool(format!(
                "kind={kind} is not drawn from a table: put the series with tn.put in run_code and show it"
            )));
        }
        let unknown = table
            .keys()
            .any(|k| !["dataset", "columns", "labels"].contains(&k.as_str()));
        let Some(Value::String(dataset)) = table.get("dataset") else {
            return Err(AppError::tool("table is {dataset, columns: [..], labels?: column}"));
        };
        if unknown {
            return Err(AppError::tool("table is {dataset, columns: [..], labels?: column}"));
        }
        let columns: Vec<String> = match table.get("columns") {
            Some(Value::Array(c)) => c.iter().map(tn_app::pyjson::py_str).collect(),
            _ => vec![],
        };
        let label_column = table.get("labels").filter(|l| !l.is_null()).map(tn_app::pyjson::py_str);
        let (d, l, iv) = tn_app::tables::plot_columns(app, dataset, &columns, label_column.as_deref())?;
        data = Some(Value::Object(d));
        labels = l;
        intervals = if BAR_KINDS.contains(&kind) {
            iv.map(Value::Object)
        } else {
            None
        };
        drawn_from = Some(dataset.clone());
    }
    if a.series.is_none() == data.is_none() {
        return Err(AppError::tool("pass exactly one of series or data"));
    }
    let needs_data = kind == "heatmap"
        || kind == "histogram_heatmap"
        || SAMPLE_PLOT_KINDS.contains(&kind)
        || BAR_KINDS.contains(&kind);
    if needs_data && data.is_none() {
        return Err(AppError::tool(format!(
            "kind={kind} takes data (a matrix or columns), not series"
        )));
    }
    if !BAR_KINDS.contains(&kind) && (a.scale != Scale::Linear || intervals.is_some()) {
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
    let wid = plot::target_workspace(app, cx.wid(), target)?;
    check_compute_opt_in(a.compute.as_deref())?;
    let unit = a.unit.as_deref();
    let drawn_from = drawn_from.as_deref();
    let null = Value::Null;
    let res = if kind == "heatmap" {
        tn_app::plot_samples::plot_heatmap(
            app,
            &wid,
            &a.question,
            data.as_ref().unwrap_or(&null),
            a.columns.as_deref(),
            labels.as_deref(),
            unit,
            drawn_from,
        )
    } else if kind == "histogram_heatmap" {
        let (Some(bounds), Some(Value::Array(rows))) = (&a.bounds, &data) else {
            return Err(AppError::tool("histogram_heatmap needs bounds and data as a matrix"));
        };
        tn_app::plot_samples::plot_bucket_heatmap(app, &wid, &a.question, rows, bounds, a.cumulative, unit)
    } else if BAR_KINDS.contains(&kind) {
        let intervals = match &intervals {
            None => None,
            Some(Value::Object(m)) => Some(m),
            Some(_) => {
                return Err(AppError::tool(
                    "intervals maps a column to one [lo, hi] or null per row",
                ));
            }
        };
        let scale = if a.scale == Scale::Ratio { "ratio" } else { "linear" };
        plot::plot_bars(
            app,
            &wid,
            &a.question,
            data.as_ref().unwrap_or(&null),
            kind,
            labels.as_deref(),
            unit,
            scale,
            intervals,
            drawn_from,
        )
    } else if SAMPLE_PLOT_KINDS.contains(&kind) {
        tn_app::plot_samples::plot_cumulative(
            app,
            &wid,
            &a.question,
            data.as_ref().unwrap_or(&null),
            kind,
            a.columns.as_deref(),
            unit,
            drawn_from,
        )
    } else if let Some(data) = &data {
        plot::plot_table(
            app,
            &wid,
            &a.question,
            data,
            a.columns.as_deref(),
            unit,
            kind,
            &asserted,
        )
    } else {
        plot::plot_inline(
            app,
            &wid,
            &a.question,
            a.series.as_deref().unwrap_or(&[]),
            unit,
            kind,
            &asserted,
        )
    }
    .map_err(bare)?;
    answer(app, &wid, res, kind == "line")
}

fn plot_csv(app: &App, cx: &Cx, a: PlotCsv) -> Result<Value, AppError> {
    let target = check_target(a.target.as_deref())?;
    let wid = plot::target_workspace(app, cx.wid(), target)?;
    check_compute_opt_in(a.compute.as_deref())?;
    let asserted = Asserted {
        metric_type: a.metric_type.as_ref().map(|m| m.name().to_string()),
        bounds_lo: a.bounds_lo,
        bounds_hi: a.bounds_hi,
    };
    let res = plot::plot_csv(app, &wid, &a.question, &a.csv, a.unit.as_deref(), &a.kind, &asserted)?;
    answer(app, &wid, res, true)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TableImport {
    name: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    csv: Option<String>,
    #[serde(default)]
    time_column: Option<String>,
    #[serde(default)]
    delimiter: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

fn table_import(app: &App, cx: &Cx, a: TableImport) -> Result<Value, AppError> {
    tn_app::tables::import_table(
        app,
        cx.wid(),
        &a.name,
        a.path.as_deref(),
        a.csv.as_deref(),
        a.time_column.as_deref(),
        a.delimiter.as_deref(),
        a.description.as_deref(),
    )
}
