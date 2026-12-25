//! Drawing data the caller supplied (port of `TelemetryService.plot_inline`, `plot_table`,
//! `plot_csv`, `plot_bars`, `_show_inline`, `plot_sample` and the parts of `show` they reach):
//! the values are stored as a fixed code output of the pseudo node `inline` (nothing re-fetches
//! them), then drawn as a line or bar panel.
//!
//! DuckDB and SQLite run on this thread's own connections (tn-store), never across an await.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::app::App;
use crate::error::{AppError, Result};
use crate::panels::{self, Panel};
use crate::plot_table::{
    InlineSeries, MAX_SERIES_PER_PANEL, MAX_WINDOWS, PlotTable, check_bar_shape, check_bar_values, check_kind,
    check_line_series_count, csv_inline_series, parse_inline_series, parse_plot_array, parse_plot_columns,
    parse_plot_csv, parse_plot_matrix, ratio_suspicion, ratio_warning, with_time_axis,
};
use crate::pyjson;
use tn_charts::spec::GroupRef;

pub const INLINE_NODE: &str = "inline";
pub const INLINE_SOURCE: &str = "inline";
pub const INLINE_EXPR: &str = "code:inline/plot";
pub const SAMPLE_EXPR: &str = "code:inline/sample";
const MIN_STEP_MS: i64 = 1_000;
const MAX_GRID_BUCKETS: i64 = 20_000;
const ACTOR: &str = "claude";

/// What a plot_* caller vouches for beyond the unit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Asserted {
    pub metric_type: Option<String>,
    pub bounds_lo: Option<f64>,
    pub bounds_hi: Option<f64>,
}

impl Asserted {
    pub fn is_empty(&self) -> bool {
        *self == Asserted::default()
    }
}

pub struct ShowResult {
    pub panel: Panel,
    pub warnings: Vec<String>,
}

/// `model/series.py series_id`: sha256 of the canonical `{source, labels}` JSON, 16 hex digits.
pub fn series_id(source: &str, labels: &Map<String, Value>) -> String {
    let mut sorted: Vec<(&String, &Value)> = labels.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let labels: Map<String, Value> = sorted.into_iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let canonical = pyjson::dumps_compact(&json!({"source": source, "labels": labels}));
    Sha256::digest(canonical.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 { a.abs() } else { gcd(b, a % b) }
}

/// (start, end, step) of the coarsest grid holding every stamp, anchored at the first.
pub fn inline_grid(stamps: &[i64]) -> Result<(i64, i64, i64)> {
    let (Some(&start), Some(&end)) = (stamps.iter().min(), stamps.iter().max()) else {
        return Err(AppError::tool("min() arg is an empty sequence"));
    };
    let mut step = stamps.iter().fold(0, |g, t| gcd(g, t - start));
    if step == 0 {
        step = MIN_STEP_MS;
    }
    if step < MIN_STEP_MS {
        return Err(AppError::tool(format!(
            "timestamps share no grid coarser than {MIN_STEP_MS} ms (their common step is {step} ms): round them to whole seconds"
        )));
    }
    let n = (end - start) / step + 1;
    if n > MAX_GRID_BUCKETS {
        return Err(AppError::tool(format!(
            "timestamps span {n} steps of {step} ms, over the {MAX_GRID_BUCKETS} limit: pass fewer or more regular points"
        )));
    }
    Ok((start, end, step))
}

/// `_inline_lineage`: `drawn_from` is the table dataset whose columns these are.
fn producer(output: &str, drawn_from: Option<&str>) -> Value {
    json!({
        "kind": "code",
        "node": INLINE_NODE,
        "output": output,
        "description": match drawn_from {
            Some(t) => format!("values of table {t}, drawn by {ACTOR}"),
            None => format!("values supplied inline by {ACTOR}, not queried"),
        },
    })
}

/// `DatasetMeta.to_dict()` of a caller-data dataset.
struct MetaOf<'a> {
    expr: &'a str,
    rng: (i64, i64, i64),
    representation: &'a str,
    output: &'a str,
    drawn_from: Option<&'a str>,
    calendar: Option<String>,
}

fn meta_json(app: &App, id: &str, m: MetaOf) -> Value {
    let (start, end, step) = m.rng;
    let (expr, representation) = (m.expr, m.representation);
    json!({
        "id": id,
        "source": INLINE_SOURCE,
        "expr": expr,
        "start_ms": start,
        "end_ms": end,
        "step_ms": step,
        "resolution_ms": step,
        "representation": representation,
        "created_at_ms": app.now_ms(),
        "partial": 0,
        "quantile": null,
        "n_min": null,
        "scheme": null,
        "histogram": null,
        "source_caveats": [],
        "derived": null,
        "failed_spans": [],
        "member_gaps": [],
        "semantics_flags": {},
        "stale_ended_series": null,
        "reset_cells": null,
        "producer": producer(m.output, m.drawn_from),
        "parents": m.drawn_from.map_or(vec![], |t| vec![t.to_string()]),
        "unit": null,
        "uncertainty": null,
        "fit": null,
        "query_language": "promql",
        "calendar_step": m.calendar,
        "series_interval": null,
        "table": null,
    })
}

fn new_dataset_id(app: &App) -> Result<String> {
    app.with(|con| Ok(tn_store::workspace_db::next_id(con, "d")?))
}

fn log_dataset(app: &App, wid: &str, id: &str, expr: &str) -> Result<()> {
    app.tx(|tx| {
        app.log
            .append(tx, wid, ACTOR, "dataset.created", Some(id), json!({"expr": expr}))?;
        Ok(())
    })
}

/// Store the series as buckets (one sample per bucket: avg = min = max) on their grid.
fn put_inline(app: &App, wid: &str, series: &[InlineSeries]) -> Result<String> {
    let stamps: Vec<i64> = series.iter().flat_map(|s| s.ts_ms.iter().copied()).collect();
    let grid = inline_grid(&stamps)?;
    let calendar = tn_model::calendar::calendar_step(&stamps).map(|c| c.label);
    let id = new_dataset_id(app)?;
    let meta = meta_json(
        app,
        &id,
        MetaOf {
            expr: INLINE_EXPR,
            rng: grid,
            representation: "bucket_agg",
            output: "plot",
            drawn_from: None,
            calendar,
        },
    );
    app.duck.transaction(|con| {
        con.execute(
            "INSERT INTO datasets VALUES (?, ?)",
            duckdb::params![id, pyjson::dumps(&meta)],
        )?;
        {
            let mut rows = con.appender("dataset_rows")?;
            for s in series {
                let mut labels = Map::new();
                labels.insert("series".into(), json!(s.label));
                let sid = series_id(INLINE_SOURCE, &labels);
                for (t, v) in s.ts_ms.iter().zip(&s.values) {
                    rows.append_row(duckdb::params![id, t, sid, v, v, v, 1i64, None::<f64>, None::<f64>])?;
                }
            }
            rows.flush()?;
        }
        for s in series {
            let mut labels = Map::new();
            labels.insert("series".into(), json!(s.label));
            con.execute(
                "INSERT OR IGNORE INTO series VALUES (?, ?)",
                duckdb::params![
                    series_id(INLINE_SOURCE, &labels),
                    pyjson::dumps_compact(&Value::Object(labels))
                ],
            )?;
        }
        Ok::<_, AppError>(())
    })?;
    log_dataset(app, wid, &id, INLINE_EXPR)?;
    Ok(id)
}

/// A windowless sample dataset: the caller's columns as supplied, None for a missing value.
pub(crate) fn put_samples(app: &App, wid: &str, table: &PlotTable, drawn_from: Option<&str>) -> Result<String> {
    let id = new_dataset_id(app)?;
    let meta = meta_json(
        app,
        &id,
        MetaOf {
            expr: SAMPLE_EXPR,
            rng: (0, 0, 0),
            representation: "samples",
            output: "sample",
            drawn_from,
            calendar: None,
        },
    );
    app.duck.transaction(|con| {
        con.execute(
            "INSERT INTO datasets VALUES (?, ?)",
            duckdb::params![id, pyjson::dumps(&meta)],
        )?;
        let mut rows = con.appender("sample_values")?;
        for (i, c) in table.columns.iter().enumerate() {
            for (r, v) in c.values.iter().enumerate() {
                let row_label = table.row_labels.as_ref().map(|l| l[r].clone());
                rows.append_row(duckdb::params![id, i as i32, c.label, v, row_label, r as i32])?;
            }
        }
        rows.flush()?;
        Ok::<_, AppError>(())
    })?;
    log_dataset(app, wid, &id, SAMPLE_EXPR)?;
    Ok(id)
}

pub fn bar_spec(baseline: f64, scale: &str, suspected: bool, intervals: Value) -> Value {
    json!({
        "baseline": baseline,
        "scale": scale,
        "order": "descending",
        "suspected_ratio": suspected,
        "intervals": intervals,
    })
}

fn layer(mark: &str, data: &str, columns: Vec<String>, bar: Value) -> Value {
    json!({
        "mark": mark,
        "data": data,
        "windows": [],
        "columns": columns,
        "color": "count",
        "quantiles": [0.5, 0.9, 0.99],
        "role": "main",
        "segment_ms": null,
        "overlap": null,
        "min_period_ms": null,
        "max_period_ms": null,
        "seasonal": null,
        "spc": null,
        "fleet": null,
        "littles": null,
        "top": null,
        "bar": bar,
    })
}

fn chart_spec(layer: Value, unit: Option<&str>, asserted: &Asserted, group: Option<&GroupRef>) -> Value {
    let provenance = unit.filter(|u| !u.is_empty()).map(|_| format!("provided by {ACTOR}"));
    let bounds = if asserted.bounds_lo.is_some() || asserted.bounds_hi.is_some() {
        json!({"lo": asserted.bounds_lo, "hi": asserted.bounds_hi, "by": ACTOR})
    } else {
        Value::Null
    };
    let typ = match &asserted.metric_type {
        Some(t) => json!({"type": t, "by": ACTOR}),
        None => Value::Null,
    };
    json!({
        "layers": [layer],
        "y": {
            "range_mode": "data",
            "unit": unit,
            "unit_provenance": provenance,
            "label": null,
            "views": [],
            "selected": null,
            "context": null,
            "asserted_bounds": bounds,
            "asserted_type": typ,
        },
        "references": {},
        "marginal": null,
        "signal": null,
        "overlays": {"normal": false, "limit": true, "ghost": false},
        "auto": null,
        "group": group.map(|g| json!({"id": g.id, "role": g.role})),
        "point_size": null,
        "view_questions": {},
    })
}

fn create_panel(app: &App, wid: &str, question: &str, spec: &Value, dataset_id: &str) -> Result<Panel> {
    app.tx(|tx| {
        let p = panels::create(tx, wid, question, spec, &[dataset_id.to_string()], app.now_ms())?;
        app.log.append(
            tx,
            wid,
            ACTOR,
            "panel.created",
            Some(&p.id),
            json!({"question": p.question}),
        )?;
        Ok(p)
    })
}

pub(crate) fn show_inline(
    app: &App,
    wid: &str,
    question: &str,
    series: &[InlineSeries],
    unit: Option<&str>,
    asserted: &Asserted,
    group: Option<&GroupRef>,
) -> Result<ShowResult> {
    check_line_series_count(series.len())?;
    let id = put_inline(app, wid, series)?;
    let spec = chart_spec(
        layer(
            "line+envelope",
            &id,
            vec![],
            bar_spec(0.0, "linear", false, Value::Null),
        ),
        unit,
        asserted,
        group,
    );
    let mut warnings = Vec::new();
    if unit.is_none() {
        warnings.push("y-axis unit unknown; pass unit to label the axis".to_string());
    }
    let panel = create_panel(app, wid, question, &spec, &id)?;
    Ok(ShowResult { panel, warnings })
}

/// plot_data(series=...).
pub fn plot_inline(
    app: &App,
    wid: &str,
    question: &str,
    series: &[Map<String, Value>],
    unit: Option<&str>,
    kind: &str,
    asserted: &Asserted,
) -> Result<ShowResult> {
    check_kind(kind)?;
    let parsed = parse_inline_series(series, app.now_ms())?;
    show_inline(app, wid, question, &parsed, unit, asserted, None)
}

/// plot_data(data=...) as lines: labelled columns or a matrix with a time column.
#[allow(clippy::too_many_arguments)]
pub fn plot_table(
    app: &App,
    wid: &str,
    question: &str,
    data: &Value,
    columns: Option<&[String]>,
    unit: Option<&str>,
    kind: &str,
    asserted: &Asserted,
) -> Result<ShowResult> {
    check_kind(kind)?;
    let table = match data {
        Value::Object(m) => parse_plot_columns(m, None, true, MAX_SERIES_PER_PANEL, false)?,
        Value::Array(rows) => parse_plot_matrix(rows, None, columns, true, MAX_SERIES_PER_PANEL)?,
        _ => return Err(AppError::tool("data must be columns or a matrix")),
    };
    let series = csv_inline_series(&with_time_axis(table)?)?;
    show_inline(app, wid, question, &series, unit, asserted, None)
}

/// plot_csv.
pub fn plot_csv(
    app: &App,
    wid: &str,
    question: &str,
    csv: &str,
    unit: Option<&str>,
    kind: &str,
    asserted: &Asserted,
) -> Result<ShowResult> {
    check_kind(kind)?;
    let table = parse_plot_csv(csv, app.now_ms())?;
    let series = csv_inline_series(&table)?;
    show_inline(app, wid, question, &series, unit, asserted, None)
}

/// plot_data(kind=bar|bar_grouped): an array or labelled columns drawn as bars named by `labels`.
#[allow(clippy::too_many_arguments)]
pub fn plot_bars(
    app: &App,
    wid: &str,
    question: &str,
    data: &Value,
    kind: &str,
    labels: Option<&[String]>,
    unit: Option<&str>,
    scale: &str,
    intervals: Option<&Map<String, Value>>,
    drawn_from: Option<&str>,
) -> Result<ShowResult> {
    let table = match data {
        Value::Object(m) => parse_plot_columns(m, labels, false, MAX_WINDOWS, false)?,
        other => parse_plot_array(other, labels)?,
    };
    check_bar_shape(kind, &table)?;
    let whiskers = check_bar_values(&table, scale, intervals)?;
    let why = if scale == "ratio" {
        None
    } else {
        ratio_suspicion(question, unit, &table)
    };
    let intervals = match whiskers {
        None => Value::Null,
        Some(w) => Value::Object(
            w.into_iter()
                .map(|(name, rows)| {
                    (
                        name,
                        json!(
                            rows.into_iter()
                                .map(|r| r.map(|(lo, hi)| json!([lo, hi])))
                                .collect::<Vec<_>>()
                        ),
                    )
                })
                .collect(),
        ),
    };
    let bar = if scale == "ratio" {
        bar_spec(1.0, "log", false, intervals)
    } else {
        bar_spec(0.0, "linear", why.is_some(), intervals)
    };
    let id = put_samples(app, wid, &table, drawn_from)?;
    let columns = table.columns.iter().map(|c| c.label.clone()).collect();
    let spec = chart_spec(layer("bar", &id, columns, bar), unit, &Asserted::default(), None);
    let panel = create_panel(app, wid, question, &spec, &id)?;
    let mut warnings = Vec::new();
    if let Some(why) = why {
        warnings.push(ratio_warning(&why));
    }
    Ok(ShowResult { panel, warnings })
}

/// One series of a stored series dataset (rows ordered by ts).
#[derive(Clone, Debug, PartialEq)]
pub struct StoredSeries {
    pub id: String,
    pub labels: Map<String, Value>,
    pub ts: Vec<i64>,
    pub avg: Vec<Option<f64>>,
    pub min: Vec<Option<f64>>,
    pub max: Vec<Option<f64>>,
    pub count: Vec<Option<i64>>,
}

/// The buckets of series dataset `id`, by series id (as `DatasetStore.get`).
pub fn stored_series(app: &App, id: &str) -> Result<Vec<StoredSeries>> {
    app.duck.with(|con| {
        let mut st = con.prepare(
            "SELECT series_id, labels FROM series WHERE series_id IN (
               SELECT DISTINCT series_id FROM dataset_rows WHERE dataset_id = ?) ORDER BY series_id",
        )?;
        let labels: Vec<(String, String)> = st
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<duckdb::Result<_>>()?;
        let mut out: Vec<StoredSeries> = labels
            .into_iter()
            .map(|(sid, l)| StoredSeries {
                id: sid,
                labels: serde_json::from_str::<Value>(&l).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default(),
                ts: vec![],
                avg: vec![],
                min: vec![],
                max: vec![],
                count: vec![],
            })
            .collect();
        let mut st = con.prepare(
            "SELECT series_id, ts_ms, avg, min, max, count FROM dataset_rows WHERE dataset_id = ? ORDER BY series_id, ts_ms",
        )?;
        let mut rows = st.query([id])?;
        while let Some(r) = rows.next()? {
            let sid: String = r.get(0)?;
            let Some(s) = out.iter_mut().find(|s| s.id == sid) else { continue };
            s.ts.push(r.get(1)?);
            s.avg.push(r.get(2)?);
            s.min.push(r.get(3)?);
            s.max.push(r.get(4)?);
            s.count.push(r.get(5)?);
        }
        Ok::<_, AppError>(out)
    })
}

/// Grid slots (bucket end times) of a dataset's meta: calendar slots, else `step_ms` apart
/// from `start_ms` (`DatasetMeta.slots`).
pub fn slots(meta: &Value) -> Vec<i64> {
    let (start, end, step) = (
        meta["start_ms"].as_i64().unwrap_or(0),
        meta["end_ms"].as_i64().unwrap_or(0),
        meta["step_ms"].as_i64().unwrap_or(0),
    );
    if let Some(cal) = meta["calendar_step"].as_str()
        && let Ok(c) = tn_model::calendar::calendar_step_of_label(cal)
        && let Ok(s) = tn_model::calendar::calendar_slots(start, end, &c)
    {
        return s;
    }
    if step <= 0 {
        return vec![start];
    }
    (0..=(end - start) / step).map(|i| start + i * step).collect()
}

/// Per series of a supplied line panel, by label: "label: n=.., missing=..".
pub fn stated_coverage(app: &App, panel: &Panel) -> Result<Vec<String>> {
    let id = panel.dataset_ids.first().cloned().unwrap_or_default();
    let meta = crate::datasets::meta(app, &id)?;
    let n_slots = slots(&meta);
    let mut rows: Vec<(String, usize)> = stored_series(app, &id)?
        .into_iter()
        .map(|s| {
            let name = s
                .labels
                .get("series")
                .map(pyjson::py_str)
                .unwrap_or_else(|| s.id.clone());
            let n = n_slots
                .iter()
                .filter(|t| s.ts.iter().zip(&s.avg).any(|(x, v)| x == *t && v.is_some()))
                .count();
            (name, n)
        })
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(rows
        .into_iter()
        .map(|(name, n)| format!("{name}: n={n}, missing={}", n_slots.len() - n))
        .collect())
}

/// The workspace a plot lands in: the Charts workspace (created on first use) for
/// target="charts", else the active one.
pub fn target_workspace(app: &App, target: Option<&str>) -> Result<String> {
    if target == Some("charts") {
        return app.with(|con| Ok(crate::workspaces::ensure_charts(con, app.now_ms())?.id));
    }
    Ok(app.active())
}

/// The panel's link; a Charts panel also brings an open UI tab to it (the Rust daemon never
/// opens a browser itself).
pub fn panel_url(app: &App, panel_id: &str, target: Option<&str>) -> String {
    let ui = &app.settings.ui_url;
    if target == Some("charts") {
        if app.ui_socket_count() > 0 {
            app.notify_ui(json!({"kind": "view", "hash": format!("#/charts/{panel_id}")}));
        }
        return format!("{ui}/#/charts/{panel_id}");
    }
    format!("{ui}/#/panel/{panel_id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn series_ids_match_python() {
        let mut l = Map::new();
        l.insert("series".into(), json!("q"));
        assert_eq!(series_id("inline", &l), "9e35f451bb441835");
        l.insert("series".into(), json!("cats"));
        assert_eq!(series_id("inline", &l), "f0a683e4f1d02d37");
    }

    #[test]
    fn grid_is_anchored_at_the_first_stamp() {
        assert_eq!(
            inline_grid(&[120_000, 240_000, 180_000]).unwrap(),
            (120_000, 240_000, 60_000)
        );
        assert_eq!(inline_grid(&[5_000]).unwrap(), (5_000, 5_000, 1_000));
        assert!(inline_grid(&[0, 500]).is_err());
    }
}
