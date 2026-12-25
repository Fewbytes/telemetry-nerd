//! Caller data drawn without a time axis (port of `TelemetryService.plot_sample`,
//! `plot_heatmap`, `plot_bucket_heatmap`, `plot_cumulative` and `core/bucket_heatmap.py`): a
//! windowless sample dataset that `show` draws column by column (heatmap, histogram, ECDF, Q-Q,
//! quantile curve, CCDF).

use serde_json::{Map, Value, json};
use tn_charts::spec::BarSpec;

use crate::app::App;
use crate::error::{AppError, Result};
use crate::plot::{ShowResult, put_samples};
use crate::plot_table::{
    MAX_MATRIX_SIDE, MAX_WINDOWS, PlotTable, check_cumulative_shape, check_matrix_rows, fmt_g, parse_plot_array,
    parse_plot_columns, parse_plot_matrix, refuse, with_time_axis,
};
use crate::show::{self, ShowArgs, ShowError};

const ACTOR: &str = "claude";

/// `plot_sample`: store the table's columns as a sample dataset and `show` it as `mark`.
#[allow(clippy::too_many_arguments)]
pub fn plot_sample(
    app: &App,
    wid: &str,
    question: &str,
    table: &PlotTable,
    unit: Option<&str>,
    mark: &str,
    bar: Option<BarSpec>,
    drawn_from: Option<&str>,
) -> Result<ShowResult> {
    let id = put_samples(app, wid, table, drawn_from)?;
    let a = ShowArgs {
        unit: unit.map(String::from),
        mark: mark.into(),
        bar,
        ..Default::default()
    };
    match show::show(app, wid, &id, question, ACTOR, &a, false, None) {
        Ok(r) => Ok(ShowResult {
            panel: r.panel,
            warnings: r.issues.into_iter().map(|i| i.message).collect(),
        }),
        Err(ShowError::Rejected(issues)) => Err(AppError::tool(ShowError::rejected_text(&issues))),
        Err(ShowError::App(e)) => Err(e),
    }
}

/// `plot_heatmap`: a matrix (at most MAX_MATRIX_SIDE rows and columns) with row and column
/// labels.
#[allow(clippy::too_many_arguments)]
pub fn plot_heatmap(
    app: &App,
    wid: &str,
    question: &str,
    data: &Value,
    columns: Option<&[String]>,
    labels: Option<&[String]>,
    unit: Option<&str>,
    drawn_from: Option<&str>,
) -> Result<ShowResult> {
    let table = match data {
        Value::Object(m) => parse_plot_columns(m, labels, false, MAX_MATRIX_SIDE, false)?,
        Value::Array(rows) => parse_plot_matrix(rows, labels, columns, false, MAX_MATRIX_SIDE)?,
        _ => return Err(refuse("empty", "matrix holds no rows")),
    };
    check_matrix_rows(&table)?;
    plot_sample(app, wid, question, &table, unit, "heatmap", None, drawn_from)
}

/// `bucket_labels`: one row label per bucket, `(lo, hi]`; a None bound is +Inf.
fn bucket_labels(bounds: &[Option<f64>]) -> Result<Vec<String>> {
    let edges: Vec<f64> = bounds.iter().map(|b| b.unwrap_or(f64::INFINITY)).collect();
    for (i, w) in edges.windows(2).enumerate() {
        if w[1].partial_cmp(&w[0]) != Some(std::cmp::Ordering::Greater) {
            return Err(refuse(
                "ts_not_increasing",
                format!("bounds must be strictly increasing, index {}", i + 1),
            ));
        }
    }
    let n = edges.len();
    if edges[..n.saturating_sub(1)]
        .iter()
        .any(|e| e.is_nan() || *e == f64::NEG_INFINITY)
        || edges.last() == Some(&f64::NEG_INFINITY)
    {
        return Err(refuse("not_finite", "bounds must be numbers (null is +Inf)"));
    }
    let Some(first) = edges.first() else {
        return Err(AppError::Internal("IndexError: list index out of range".into()));
    };
    let mut labels = vec![format!("<= {}", fmt_g(*first))];
    labels.extend(edges.windows(2).map(|w| format!("({}, {}]", fmt_g(w[0]), fmt_g(w[1]))));
    Ok(labels)
}

fn stamp(ms: i64) -> String {
    let iso = tn_model::time::iso(ms);
    format!("{}Z", &iso[..19])
}

/// `bucket_heatmap_columns`: heatmap columns (one per interval, named by its end time) and row
/// labels (one per bucket).
fn bucket_heatmap_columns(
    table: &PlotTable,
    bounds: &[Option<f64>],
    cumulative: bool,
) -> Result<(Map<String, Value>, Vec<String>)> {
    let rows = bucket_labels(bounds)?;
    if table.columns.len() != bounds.len() {
        return Err(refuse(
            "ragged",
            format!(
                "{} bounds but {} bucket columns: one column per bound",
                bounds.len(),
                table.columns.len()
            ),
        ));
    }
    let time = table.time_ms.clone().unwrap_or_default();
    let snapshots: Vec<Vec<Option<f64>>> = (0..time.len())
        .map(|t| table.columns.iter().map(|c| c.values[t]).collect())
        .collect();
    let mut out = Map::new();
    if !cumulative {
        for (t, snap) in snapshots.iter().enumerate() {
            if snap.iter().any(|v| v.is_some_and(|v| v < 0.0)) {
                return Err(refuse(
                    "not_finite",
                    format!("row {t}: a bucket count is negative; if the buckets are cumulative, pass cumulative=true"),
                ));
            }
        }
        for (ms, snap) in time.iter().zip(&snapshots) {
            out.insert(stamp(*ms), json!(snap));
        }
        return Ok((out, rows));
    }
    if snapshots.len() < 2 {
        return Err(refuse(
            "empty",
            "cumulative buckets need at least 2 snapshots to difference",
        ));
    }
    let per_bucket: Vec<Vec<Option<f64>>> = snapshots
        .iter()
        .map(|snap| {
            let mut prev = Some(0.0);
            snap.iter()
                .map(|v| {
                    let d = match (*v, prev) {
                        (Some(v), Some(p)) if v >= p => Some(v - p),
                        _ => None,
                    };
                    prev = *v;
                    d
                })
                .collect()
        })
        .collect();
    for t in 1..per_bucket.len() {
        let cells: Vec<Option<f64>> = per_bucket[t - 1]
            .iter()
            .zip(&per_bucket[t])
            .map(|(a, b)| match (a, b) {
                (Some(a), Some(b)) if b >= a => Some(b - a),
                _ => None,
            })
            .collect();
        out.insert(stamp(time[t]), json!(cells));
    }
    Ok((out, rows))
}

/// `plot_bucket_heatmap`: histograms over time (time x the source's own buckets).
pub fn plot_bucket_heatmap(
    app: &App,
    wid: &str,
    question: &str,
    data: &[Value],
    bounds: &[Option<f64>],
    cumulative: bool,
    unit: Option<&str>,
) -> Result<ShowResult> {
    let table = with_time_axis(parse_plot_matrix(data, None, None, true, MAX_MATRIX_SIDE)?)?;
    let (columns, rows) = bucket_heatmap_columns(&table, bounds, cumulative)?;
    plot_heatmap(
        app,
        wid,
        question,
        &Value::Object(columns),
        None,
        Some(&rows),
        unit,
        None,
    )
}

/// `plot_cumulative`: an array, labelled columns or a matrix drawn as `kind` (histogram, ecdf,
/// qq, quantile_curve, ccdf), at most MAX_WINDOWS columns compared.
#[allow(clippy::too_many_arguments)]
pub fn plot_cumulative(
    app: &App,
    wid: &str,
    question: &str,
    data: &Value,
    kind: &str,
    columns: Option<&[String]>,
    unit: Option<&str>,
    drawn_from: Option<&str>,
) -> Result<ShowResult> {
    let table = match data {
        Value::Object(m) => parse_plot_columns(m, None, false, MAX_WINDOWS, true)?,
        Value::Array(items) if items.iter().all(|v| v.is_number() || v.is_null() || v.is_boolean()) => {
            parse_plot_array(data, None)?
        }
        Value::Array(rows) => parse_plot_matrix(rows, None, columns, false, MAX_WINDOWS)?,
        _ => return Err(refuse("empty", "matrix holds no rows")),
    };
    check_cumulative_shape(kind, &table)?;
    plot_sample(app, wid, question, &table, unit, kind, None, drawn_from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_labels_as_python() {
        assert_eq!(
            bucket_labels(&[Some(0.1), Some(0.5), Some(1.0), None]).unwrap(),
            vec!["<= 0.1", "(0.1, 0.5]", "(0.5, 1]", "(1, inf]"]
        );
        assert_eq!(stamp(1_767_567_600_000), "2026-01-04T23:00:00Z");
    }
}
