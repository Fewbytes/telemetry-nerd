//! What the UI draws for a windowless sample dataset (port of `core/sample_heatmap.py`,
//! `sample_histogram.py`, `sample_cumulative.py` and `DatasetStore.get_samples` /
//! `get_sample_row_labels`): a matrix as a heatmap, columns as a histogram over shared edges, or
//! one point-mass bucket per distinct value for the cumulative views (ECDF, Q-Q, quantile
//! curve, CCDF).

use serde_json::{Map, Value, json};

use crate::app::App;
use crate::error::{AppError, Result};
use crate::panels::Panel;
use crate::plot_table::fmt_g;
use crate::pyjson::repr_str;

const ROW_LABEL_PREFIX: &str = "r";
/// Freedman-Diaconis on a heavy-tailed column can ask for thousands
const MAX_SAMPLE_BINS: usize = 200;
const BIN_RULE: &str = "Freedman-Diaconis";

/// The sample's columns in order, values as supplied (None: missing).
pub fn sample_columns(app: &App, id: &str) -> Result<Vec<(String, Vec<Option<f64>>)>> {
    let meta = crate::dataset_store::meta(app, id)?;
    if meta.representation != "samples" {
        return Err(AppError::invalid(format!(
            "dataset {id} is {}, not a sample",
            meta.representation
        )));
    }
    app.duck.with(|con| {
        let mut st =
            con.prepare("SELECT label, value FROM sample_values WHERE dataset_id = ? ORDER BY column_ix, row_ix")?;
        let mut columns: Vec<(String, Vec<Option<f64>>)> = Vec::new();
        let mut rows = st.query([id])?;
        while let Some(r) = rows.next()? {
            let label: String = r.get(0)?;
            let v: Option<f64> = r.get(1)?;
            match columns.iter_mut().find(|(l, _)| *l == label) {
                Some((_, vs)) => vs.push(v),
                None => columns.push((label, vec![v])),
            }
        }
        Ok::<_, AppError>(columns)
    })
}

/// The matrix row names stored with a sample dataset, or None when rows are unnamed.
pub fn sample_row_labels(app: &App, id: &str) -> Result<Option<Vec<String>>> {
    app.duck.with(|con| {
        let mut st =
            con.prepare("SELECT row_label FROM sample_values WHERE dataset_id = ? AND column_ix = 0 ORDER BY row_ix")?;
        let labels: Vec<Option<String>> = st.query_map([id], |r| r.get(0))?.collect::<duckdb::Result<_>>()?;
        if labels.first().is_none_or(Option::is_none) {
            return Ok(None);
        }
        Ok::<_, AppError>(Some(labels.into_iter().map(Option::unwrap_or_default).collect()))
    })
}

fn head(kind: &str, panel: &Panel, meta: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("kind".into(), json!(kind));
    out.insert("panel".into(), panel.to_json());
    out.insert("dataset".into(), meta.clone());
    out.insert("caveats".into(), json!([]));
    out.insert("effective_step_ms".into(), meta["step_ms"].clone());
    out
}

fn layer_columns(panel: &Panel) -> Vec<String> {
    panel.spec["layers"][0]["columns"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
        .unwrap_or_default()
}

fn column<'a>(columns: &'a [(String, Vec<Option<f64>>)], label: &str) -> Result<&'a [Option<f64>]> {
    columns
        .iter()
        .find(|(l, _)| l == label)
        .map(|(_, v)| v.as_slice())
        .ok_or_else(|| AppError::Internal(format!("KeyError: {}", repr_str(label))))
}

/// `sample_heatmap_payload`: row and column labels, cells (row-major), the colour scale's
/// min and max and the sentence stating the colour mapping.
pub fn heatmap_payload(app: &App, panel: &Panel, meta: &Value, id: &str) -> Result<Map<String, Value>> {
    let columns = sample_columns(app, id)?;
    let row_labels = sample_row_labels(app, id)?;
    let labels: Vec<&String> = columns.iter().map(|(l, _)| l).collect();
    let row_count = columns.first().map_or(0, |(_, v)| v.len());
    let rows: Vec<String> =
        row_labels.unwrap_or_else(|| (0..row_count).map(|r| format!("{ROW_LABEL_PREFIX}{r}")).collect());
    let cells: Vec<Vec<Option<f64>>> = (0..row_count)
        .map(|r| columns.iter().map(|(_, v)| v.get(r).copied().flatten()).collect())
        .collect();
    let drawn: Vec<f64> = cells.iter().flatten().flatten().copied().collect();
    if drawn.is_empty() {
        return Err(AppError::invalid(
            "every cell of the matrix is missing: nothing to draw",
        ));
    }
    let lo = drawn.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = drawn.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let missing = row_count * labels.len() - drawn.len();
    let mut legend = format!(
        "colour: linear from {} (darkest) to {} (lightest)",
        fmt_g(lo),
        fmt_g(hi)
    );
    if missing > 0 {
        legend += &format!("; blank: {missing} missing cells");
    }
    let mut out = head("sample_heatmap", panel, meta);
    out.insert("row_labels".into(), json!(rows));
    out.insert("column_labels".into(), json!(labels));
    out.insert("cells".into(), json!(cells));
    out.insert("min".into(), json!(lo));
    out.insert("max".into(), json!(hi));
    out.insert(
        "legend".into(),
        json!(format!("{row_count} rows x {} columns; {legend}", labels.len())),
    );
    Ok(out)
}

/// numpy's linear percentile of a sorted array (`np.percentile(x, q)`).
fn percentile(sorted: &[f64], q: f64) -> f64 {
    tn_model::samples::np_quantile_sorted(sorted, q / 100.0)
}

/// `np.linspace(first, last, n + 1)`.
fn linspace(first: f64, last: f64, bins: usize) -> Vec<f64> {
    let div = bins as f64;
    let delta = last - first;
    let step = delta / div;
    let mut out: Vec<f64> = (0..=bins)
        .map(|i| {
            let y = if step == 0.0 {
                i as f64 / div * delta
            } else {
                i as f64 * step
            };
            y + first
        })
        .collect();
    if let Some(l) = out.last_mut() {
        *l = last;
    }
    out
}

/// `np.histogram_bin_edges(pooled, bins="fd")`, or `bins` equal-width bins.
fn bin_edges(pooled: &[f64], bins: Option<usize>) -> Vec<f64> {
    let mut first = pooled.iter().copied().fold(f64::INFINITY, f64::min);
    let mut last = pooled.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if first == last {
        first -= 0.5;
        last += 0.5;
    }
    let n = match bins {
        Some(b) => b,
        None => {
            let mut sorted = pooled.to_vec();
            sorted.sort_by(f64::total_cmp);
            let iqr = percentile(&sorted, 75.0) - percentile(&sorted, 25.0);
            let width = 2.0 * iqr * (pooled.len() as f64).powf(-1.0 / 3.0);
            if width != 0.0 {
                ((last - first) / width).ceil() as usize
            } else {
                1
            }
        }
    };
    linspace(first, last, n)
}

/// `np.histogram(values, bins=edges)[0]`: left-closed bins, the last closed on both sides.
fn counts(values: &[f64], edges: &[f64]) -> Vec<i64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let left = |e: f64| sorted.partition_point(|x| *x < e);
    let right = |e: f64| sorted.partition_point(|x| *x <= e);
    let mut cum: Vec<usize> = edges[..edges.len() - 1].iter().map(|e| left(*e)).collect();
    cum.push(right(edges[edges.len() - 1]));
    cum.windows(2).map(|w| w[1] as i64 - w[0] as i64).collect()
}

/// `sample_histogram_payload`: per compared column its n, missing and counts over shared edges.
pub fn histogram_payload(app: &App, panel: &Panel, meta: &Value, id: &str) -> Result<Map<String, Value>> {
    let columns = sample_columns(app, id)?;
    let mut drawn: Vec<(String, Vec<f64>, usize)> = Vec::new();
    for label in layer_columns(panel) {
        let all = column(&columns, &label)?;
        drawn.push((label.clone(), all.iter().flatten().copied().collect(), all.len()));
    }
    let pooled: Vec<f64> = drawn.iter().flat_map(|(_, v, _)| v.iter().copied()).collect();
    if pooled.is_empty() {
        return Err(AppError::invalid(
            "every value of the compared columns is missing: nothing to draw",
        ));
    }
    let mut edges = bin_edges(&pooled, None);
    let mut rule = format!("{BIN_RULE} rule");
    if edges.len() - 1 > MAX_SAMPLE_BINS {
        edges = bin_edges(&pooled, Some(MAX_SAMPLE_BINS));
        rule = format!("{MAX_SAMPLE_BINS} equal-width bins (the {BIN_RULE} rule asked for more)");
    }
    let series: Vec<Value> = drawn
        .iter()
        .map(|(label, values, total)| {
            json!({"label": label, "n": values.len(), "missing": total - values.len(), "counts": counts(values, &edges)})
        })
        .collect();
    let text = drawn
        .iter()
        .map(|(label, values, total)| format!("{label}: n={}, missing={}", values.len(), total - values.len()))
        .collect::<Vec<_>>()
        .join("; ");
    let mut out = head("sample_histogram", panel, meta);
    out.insert("mark".into(), panel.spec["layers"][0]["mark"].clone());
    out.insert(
        "text".into(),
        json!(format!("{text}; {} bins, {rule}", edges.len() - 1)),
    );
    out.insert("edges".into(), json!(edges));
    out.insert("series".into(), json!(series));
    out.insert("bin_rule".into(), json!(rule));
    Ok(out)
}

/// `sample_cumulative_payload`: a `kind: "histogram"` payload with one series whose windows are
/// the compared columns, one point-mass bucket per distinct value.
pub fn cumulative_payload(app: &App, panel: &Panel, meta: &Value, id: &str) -> Result<Map<String, Value>> {
    let columns = sample_columns(app, id)?;
    let mut windows = Vec::new();
    for label in layer_columns(panel) {
        let all = column(&columns, &label)?;
        let mut values: Vec<f64> = all.iter().flatten().copied().collect();
        if values.is_empty() {
            return Err(AppError::invalid(format!(
                "column {} has no values, every one is missing",
                repr_str(&label)
            )));
        }
        let n = values.len();
        values.sort_by(f64::total_cmp);
        let mut distinct: Vec<f64> = Vec::new();
        let mut c: Vec<i64> = Vec::new();
        for v in values {
            if distinct.last() == Some(&v) {
                *c.last_mut().unwrap_or(&mut 0) += 1;
            } else {
                distinct.push(v);
                c.push(1);
            }
        }
        windows.push(json!({
            "label": label,
            "start_ms": 0,
            "end_ms": 0,
            "n": n as f64,
            "columns": n,
            "missing": all.len() - n,
            "lo": distinct,
            "hi": distinct,
            "c": c,
        }));
    }
    let mut out = head("histogram", panel, meta);
    out.insert("mark".into(), panel.spec["layers"][0]["mark"].clone());
    out.insert("value_merge".into(), json!(1));
    out.insert(
        "series".into(),
        json!([{"id": "sample", "labels": {}, "windows": windows}]),
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fd_edges_as_numpy() {
        // np.histogram_bin_edges([0.1, 0.12, 0.2, 0.25, 0.3, 0.31, 0.5, 0.8, 1.2, 0.15, 0.12], "fd")
        let xs = [0.1, 0.12, 0.2, 0.25, 0.3, 0.31, 0.5, 0.8, 1.2, 0.15, 0.12];
        let e = bin_edges(&xs, None);
        assert_eq!(
            e,
            vec![
                0.1,
                0.31999999999999995,
                0.5399999999999999,
                0.7599999999999999,
                0.9799999999999999,
                1.2
            ]
        );
        assert_eq!(bin_edges(&[3.5], None), vec![3.0, 4.0]);
        assert_eq!(counts(&[1.0, 2.0, 2.0, 3.0], &[1.0, 2.0, 3.0]), vec![1, 3]);
    }
}
