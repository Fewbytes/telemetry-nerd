//! What the UI draws for a panel (`TelemetryService.panel_data` / `_panel_payload`), for the
//! panels the Rust daemon makes so far: lines and bars of data the caller supplied. Any other
//! panel answers "not yet ported" rather than a payload the Python daemon would not give.

use serde_json::{Map, Value, json};

use crate::app::App;
use crate::error::{AppError, Result};
use crate::panels::{self, Panel};
use crate::plot::{INLINE_NODE, StoredSeries, slots, stored_series};

const OK: i64 = 0;
const PARTIAL: i64 = 1;
const EMPTY: i64 = 2;
const ABSENT: i64 = 3;
const UNKNOWN: i64 = 4;
const SUPPLIED: i64 = 128;
const RUG_SERIES_CAP: usize = 5;

const CODE_OUTPUT: &str = "Data supplied by Claude, not queried from a source. Fixed data: never re-queried; no \
operating profile, reference windows or catalog context.";
const UNDETERMINED_BASIS: &str = "no type from the caller, and the data has no source to ask";
const FIXED: &str = "a code output is fixed data: no operating profile, limit or last-week window";

fn not_ported(panel_id: &str, what: &str) -> AppError {
    AppError::NotPorted(format!(
        "panel data of {panel_id} ({what}) is not yet ported to the Rust daemon"
    ))
}

/// `GET /api/panels/{id}/data?width=`: the render core of every panel (no compute features).
pub fn panel_data(app: &App, wid: &str, panel_id: &str, width_px: i64) -> Result<Value> {
    panel_data_with(app, wid, panel_id, width_px, true, None)
}

/// `TelemetryService.panel_data`: the render core plus the compute features the panel opted in
/// to, narrowed to `compute` (None: all; empty: the render core only). With no compute to serve
/// them, any feature to serve refuses (compute_unavailable under TN_COMPUTE=off).
pub fn panel_data_with(
    app: &App,
    wid: &str,
    panel_id: &str,
    width_px: i64,
    marginal: bool,
    compute: Option<&[String]>,
) -> Result<Value> {
    let panel = app.ws(wid, |con| panels::get(con, panel_id))?;
    let served = crate::panel_payload::wanted(&panel.spec, compute, marginal);
    let recorded = crate::panel_payload::recorded(&panel.spec);
    let missing: Vec<&str> = recorded
        .iter()
        .filter(|f| (**f == "analysis" || **f == "filter") && !served.contains(f))
        .copied()
        .collect();
    if !missing.is_empty() {
        return Err(AppError::invalid(format!(
            "compute_required: {panel_id} is compute output ({}) and has no render-core form; read it with its \
             compute features",
            missing.join(", ")
        )));
    }
    if !served.is_empty() {
        let plain = if served.iter().any(|f| *f == "analysis" || *f == "filter") {
            "show its dataset as a new panel"
        } else {
            "read it with compute=none"
        };
        crate::show::need_compute(app, &served, plain)?;
    }
    let dataset_id = panel.datasets.first().cloned().unwrap_or_default();
    let layer0 = panel.spec["layers"][0].clone();
    let mark = layer0["mark"].as_str().unwrap_or_default().to_string();
    let meta = crate::datasets::meta(app, &dataset_id)?;
    if crate::show::ANALYSIS_MARKS.contains(&mark.as_str()) {
        // an analysis panel: its own payload, no series
        let mut out = Map::new();
        out.insert("panel".into(), panel.to_json());
        out.insert("dataset".into(), meta);
        if let Value::Object(a) = app.panel_analysis(&dataset_id, &layer0, width_px)? {
            out.extend(a);
        }
        out.insert("compute".into(), json!(served));
        return Ok(Value::Object(out));
    }
    let supplied = meta["producer"]["kind"] == "code"
        && meta["producer"]["node"] == INLINE_NODE
        && meta["parents"].as_array().is_none_or(Vec::is_empty)
        && meta["derived"].is_null();
    let representation = meta["representation"].as_str().unwrap_or_default().to_string();
    let mut out = if representation == "samples" {
        // `_panel_payload`: a sample is drawn by its mark, whoever supplied it
        match mark.as_str() {
            "heatmap" => crate::sample_payload::heatmap_payload(app, &panel, &meta, &dataset_id)?,
            "bar" => bar_payload(app, &panel, &meta, &dataset_id)?,
            m if crate::plot_table::CUMULATIVE_KINDS.contains(&m) => {
                crate::sample_payload::cumulative_payload(app, &panel, &meta, &dataset_id)?
            }
            _ => crate::sample_payload::histogram_payload(app, &panel, &meta, &dataset_id)?,
        }
    } else if representation == "table" {
        // a table has no series: DatasetStore.get refuses it, naming what to do instead
        crate::dataset_store::get(app, &dataset_id)?;
        return Err(not_ported(panel_id, "a table dataset"));
    } else if supplied {
        if panel.spec["overlays"]["normal"] == true || panel.spec["layers"].as_array().is_some_and(|l| l.len() != 1) {
            return Err(not_ported(panel_id, "a panel not drawn from plot_data/plot_csv"));
        }
        match (representation.as_str(), mark.as_str()) {
            ("bucket_agg", "line+envelope") => time_payload(app, &panel, &meta, &dataset_id, width_px)?,
            _ => return Err(not_ported(panel_id, &format!("{representation} drawn as {mark}"))),
        }
    } else {
        match representation.as_str() {
            "estimate" => {
                // a fit is only made by run_code (tn.put_fit, 69ix.26)
                return Err(not_ported(panel_id, &format!("{representation} drawn as {mark}")));
            }
            "distribution" => crate::panel_payload::distribution_payload(app, &panel, width_px)?,
            _ => crate::panel_payload::time_payload(app, &panel, width_px, &served)?,
        }
    };
    out.insert("compute".into(), json!(served));
    Ok(Value::Object(out))
}

/// `core/sample_bar.py sample_bar_payload`.
fn bar_payload(app: &App, panel: &Panel, meta: &Value, dataset_id: &str) -> Result<Map<String, Value>> {
    let (columns, row_labels) = app.duck.with(|con| {
        let mut st =
            con.prepare("SELECT label, value FROM sample_values WHERE dataset_id = ? ORDER BY column_ix, row_ix")?;
        let mut columns: Vec<(String, Vec<Option<f64>>)> = Vec::new();
        let mut rows = st.query([dataset_id])?;
        while let Some(r) = rows.next()? {
            let label: String = r.get(0)?;
            let v: Option<f64> = r.get(1)?;
            match columns.iter_mut().find(|(l, _)| *l == label) {
                Some((_, vs)) => vs.push(v),
                None => columns.push((label, vec![v])),
            }
        }
        let mut st =
            con.prepare("SELECT row_label FROM sample_values WHERE dataset_id = ? AND column_ix = 0 ORDER BY row_ix")?;
        let labels: Vec<Option<String>> = st
            .query_map([dataset_id], |r| r.get(0))?
            .collect::<duckdb::Result<_>>()?;
        Ok::<_, AppError>((
            columns,
            labels.into_iter().collect::<Option<Vec<String>>>().unwrap_or_default(),
        ))
    })?;
    let layer = &panel.spec["layers"][0];
    let bar = &layer["bar"];
    let intervals = bar["intervals"].as_object().cloned().unwrap_or_default();
    let series: Vec<Value> = layer["columns"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_str)
        .map(|name| {
            let values = columns
                .iter()
                .find(|(l, _)| l == name)
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            let rows: Vec<Value> = row_labels
                .iter()
                .zip(values)
                .enumerate()
                .map(|(i, (lab, v))| {
                    let mut row = Map::new();
                    row.insert("label".into(), json!(lab));
                    row.insert("value".into(), json!(v));
                    if let Some(Value::Array(iv)) = intervals.get(name).and_then(|rows| rows.get(i))
                        && iv.len() == 2
                    {
                        row.insert("lo".into(), iv[0].clone());
                        row.insert("hi".into(), iv[1].clone());
                    }
                    Value::Object(row)
                })
                .collect();
            json!({"label": name, "rows": rows})
        })
        .collect();
    let ratio = bar["baseline"].as_f64() == Some(1.0) && bar["scale"] == "log";
    let mut out = Map::new();
    out.insert("kind".into(), json!("bar"));
    out.insert("panel".into(), panel.to_json());
    out.insert("dataset".into(), meta.clone());
    out.insert(
        "caveats".into(),
        if bar["suspected_ratio"] == true {
            json!(["ratio_on_zero_baseline"])
        } else {
            json!([])
        },
    );
    out.insert("effective_step_ms".into(), meta["step_ms"].clone());
    out.insert(
        "order".into(),
        json!(if series.len() == 1 { "descending" } else { "given" }),
    );
    out.insert("series".into(), json!(series));
    out.insert("scale".into(), json!(if ratio { "ratio" } else { "linear" }));
    Ok(out)
}

/// A bucket_state row of supplied data (model/bucket_state.py `supplied`, `coarsen`).
#[derive(Clone, Debug)]
struct StateRow {
    ts: i64,
    observed: f64,
    expected: f64,
    state: i64,
    flags: i64,
}

/// Sample-mean rebucketing of one series (analysis/resample.py `rebucket`, counts known).
fn rebucket(s: &StoredSeries, k: i64) -> StoredSeries {
    let mut out = StoredSeries {
        ts: vec![],
        avg: vec![],
        min: vec![],
        max: vec![],
        count: vec![],
        ..s.clone()
    };
    let mut i = 0;
    while i < s.ts.len() {
        let end = (s.ts[i] + k - 1).div_euclid(k) * k;
        let mut j = i;
        let (mut wsum, mut weight, mut total) = (0.0, 0i64, 0i64);
        let (mut lo, mut hi): (Option<f64>, Option<f64>) = (None, None);
        let mut has_value = false;
        while j < s.ts.len() && (s.ts[j] + k - 1).div_euclid(k) * k == end {
            let c = s.count[j].unwrap_or(0);
            total += c;
            if let Some(a) = s.avg[j] {
                has_value = true;
                wsum += a * c as f64;
                weight += c;
            }
            lo = match (lo, s.min[j]) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            hi = match (hi, s.max[j]) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            j += 1;
        }
        out.ts.push(end);
        out.avg.push((weight > 0).then(|| wsum / weight as f64));
        out.min.push(lo);
        out.max.push(hi);
        out.count.push(has_value.then_some(total));
        i = j;
    }
    out
}

fn coarsen(rows: &[StateRow], k: i64) -> Vec<StateRow> {
    let mut out: Vec<StateRow> = Vec::new();
    let mut seen: Vec<bool> = Vec::new();
    let mut gap: Vec<bool> = Vec::new();
    for r in rows {
        let end = (r.ts + k - 1).div_euclid(k) * k;
        if out.last().is_none_or(|o| o.ts != end) {
            out.push(StateRow {
                ts: end,
                observed: 0.0,
                expected: 0.0,
                state: OK,
                flags: 0,
            });
            seen.push(false);
            gap.push(false);
        }
        let i = out.len() - 1;
        out[i].observed += r.observed;
        out[i].expected += r.expected;
        out[i].flags |= r.flags;
        seen[i] |= r.state == OK || r.state == PARTIAL;
        gap[i] |= r.state == PARTIAL || r.state == EMPTY;
    }
    for (i, o) in out.iter_mut().enumerate() {
        o.state = if !seen[i] {
            EMPTY
        } else if gap[i] {
            PARTIAL
        } else {
            OK
        };
    }
    out
}

/// Contiguous bucket ends -> time spans; a bucket ending at t covers (t - step, t].
fn runs(ts: &[i64], step: i64) -> Vec<[i64; 2]> {
    let mut sorted = ts.to_vec();
    sorted.sort();
    let mut out: Vec<[i64; 2]> = Vec::new();
    for t in sorted {
        match out.last_mut() {
            Some(last) if t - last[1] == step => last[1] = t,
            _ => out.push([t - step, t]),
        }
    }
    out
}

fn series_name(labels: &Map<String, Value>) -> String {
    let mut kv: Vec<(&String, &Value)> = labels.iter().collect();
    kv.sort_by(|a, b| a.0.cmp(b.0));
    let inner = kv
        .iter()
        .map(|(k, v)| format!("{k}=\"{}\"", crate::pyjson::py_str(v)))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{{inner}}}")
}

fn caveat(code: &str, severity: &str, message: String, source: &str, place: Value) -> Value {
    json!({"code": code, "severity": severity, "message": message, "source": source, "where": place})
}

/// Every series never falls and rises overall (at least 3 values): a counter's running total.
fn only_rises(series: &[StoredSeries]) -> bool {
    let mut seen = false;
    for s in series {
        let xs: Vec<f64> = s.avg.iter().flatten().copied().collect();
        if xs.len() < 3 || xs[xs.len() - 1] <= xs[0] || xs.windows(2).any(|w| w[1] < w[0]) {
            return false;
        }
        seen = true;
    }
    seen
}

fn worst_rank(states: &[i64]) -> usize {
    [UNKNOWN, EMPTY, PARTIAL, ABSENT]
        .iter()
        .position(|w| states.contains(w))
        .unwrap_or(4)
}

fn time_payload(app: &App, panel: &Panel, meta: &Value, dataset_id: &str, width_px: i64) -> Result<Map<String, Value>> {
    let step = meta["step_ms"].as_i64().unwrap_or(0).max(1);
    let (start, end) = (
        meta["start_ms"].as_i64().unwrap_or(0),
        meta["end_ms"].as_i64().unwrap_or(0),
    );
    let stored = stored_series(app, dataset_id)?;
    let asserted = panel.spec["y"]["asserted_type"]["type"]
        .as_str()
        .is_some_and(|t| !t.is_empty());
    // an undetermined type may be a percentile: never merged across time (t2e5.6)
    let calendar = !meta["calendar_step"].is_null();
    let effective = if asserted && !calendar {
        let n = (end - start) / step + 1;
        step * 1.max((n + width_px.max(1) - 1) / width_px.max(1))
    } else {
        step
    };
    let table: Vec<StoredSeries> = if effective == step {
        stored.clone()
    } else {
        stored.iter().map(|s| rebucket(s, effective)).collect()
    };
    let series: Vec<Value> = table
        .iter()
        .map(|s| {
            json!({"id": s.id, "labels": s.labels, "ts": s.ts, "avg": s.avg, "min": s.min, "max": s.max, "count": s.count})
        })
        .collect();
    let mut located: Vec<Value> = vec![caveat(
        "code_output",
        "info",
        CODE_OUTPUT.into(),
        "code:inline",
        Value::Null,
    )];
    if !asserted {
        located.push(caveat(
            "type_undetermined",
            "info",
            format!(
                "Type undetermined ({UNDETERMINED_BASIS}): drawn under the cautious model. It may be a percentile, so \
                 nothing is merged across time: every point is at its own step."
            ),
            "cautious",
            Value::Null,
        ));
        if only_rises(&table) {
            located.push(caveat(
                "possibly_counter",
                "info",
                "Type unknown, may need rate(): every series only rises, like a counter's running total, so it is \
                 drawn raw. If it is a counter, difference it into a per-interval rate before drawing."
                    .into(),
                "cautious",
                Value::Null,
            ));
        }
    }
    // coverage: a value per slot or none, nothing inferred (bucket_state `supplied`)
    let grid = slots(meta);
    let mut rug: Vec<(usize, String, Value)> = Vec::new();
    for s in &stored {
        let rows: Vec<StateRow> = grid
            .iter()
            .map(|t| {
                let have = s.ts.iter().zip(&s.avg).any(|(x, v)| x == t && v.is_some());
                StateRow {
                    ts: *t,
                    observed: if have { 1.0 } else { 0.0 },
                    expected: 1.0,
                    state: if have { OK } else { EMPTY },
                    flags: SUPPLIED,
                }
            })
            .collect();
        let rows = if effective != step {
            coarsen(&rows, effective)
        } else {
            rows
        };
        let gaps: Vec<i64> = rows
            .iter()
            .filter(|r| r.state == EMPTY || r.state == PARTIAL)
            .map(|r| r.ts)
            .collect();
        if !gaps.is_empty() {
            let n = rows.iter().map(|r| r.observed).sum::<f64>() as i64;
            let total = rows.iter().map(|r| r.expected).sum::<f64>() as i64;
            located.push(caveat(
                "missing_data",
                "warn",
                format!(
                    "{}: no value supplied at {} of {total} steps (n={n}, missing={}).",
                    series_name(&s.labels),
                    total - n,
                    total - n
                ),
                "supplied",
                json!({"spans": runs(&gaps, effective), "series": [s.id]}),
            ));
        }
        let states: Vec<i64> = rows.iter().map(|r| r.state).collect();
        if states.iter().any(|x| *x != OK) {
            rug.push((
                worst_rank(&states),
                s.id.clone(),
                json!({
                    "id": s.id,
                    "ts": rows.iter().map(|r| r.ts).collect::<Vec<_>>(),
                    "state": states,
                    "observed": rows.iter().map(|r| r.observed).collect::<Vec<_>>(),
                    "expected": rows.iter().map(|r| r.expected).collect::<Vec<_>>(),
                    "flags": rows.iter().map(|r| r.flags).collect::<Vec<_>>(),
                }),
            ));
        }
    }
    rug.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let more = rug.len().saturating_sub(RUG_SERIES_CAP);
    let rug: Vec<Value> = rug.into_iter().take(RUG_SERIES_CAP).map(|r| r.2).collect();
    let mut caveats: Vec<String> = Vec::new();
    for c in &located {
        let code = c["code"].as_str().unwrap_or_default().to_string();
        if c["severity"] != "info" && !caveats.contains(&code) {
            caveats.push(code);
        }
    }
    let off = json!({"available": false, "reason": FIXED});
    let overlays = json!({
        "flags": panel.spec["overlays"],
        "normal": off,
        "limit": off,
        "ghost": {"available": false, "reason": FIXED, "loaded": false, "label": "last week"},
    });
    let mut out = Map::new();
    out.insert("kind".into(), json!("time"));
    out.insert("marginal".into(), Value::Null);
    out.insert("index".into(), Value::Null);
    out.insert("overlays".into(), overlays);
    out.insert("panel".into(), panel.to_json());
    out.insert("dataset".into(), meta.clone());
    out.insert("effective_step_ms".into(), json!(effective));
    out.insert("series".into(), json!(series));
    out.insert("bucket_state".into(), json!(rug));
    out.insert("bucket_state_more".into(), json!(more));
    out.insert("located".into(), json!(located));
    out.insert("caveats".into(), json!(caveats));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_cover_the_bucket_before_each_end() {
        assert_eq!(runs(&[180, 120, 300], 60), vec![[60, 180], [240, 300]]);
    }
}
