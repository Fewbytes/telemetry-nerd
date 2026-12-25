//! What the UI draws for a panel of a dataset queried from a source (port of
//! `TelemetryService._panel_payload` and `_distribution_panel_data`, `_overlays`, `_type_caution`
//! and `core/panel_payloads.py`): the render core. Compute features (marginal, filter, normal
//! band, analysis) are compute output: with TN_COMPUTE=off they refuse as Python does.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Map, Value, json};
use tn_charts::cautious::{TypeCaution, caution_messages, only_rises, type_caution};
use tn_charts::indexed::{shifted, window_baselines};
use tn_charts::series_cut::{NO_NORMAL, fold, others_baseline, split};
use tn_charts::spec::{ChartSpec, Mark, WINDOW_MARKS};
use tn_model::bucket_state::{ComputeOptions, Mode, State, StateRow, coarsen, compute, grid};
use tn_model::caveats::{Caveat, Severity, Where, from_bucket_state, interval_caveats, runs};
use tn_model::dataset::DatasetMeta;
use tn_model::distlod::{
    CoverColumn, FACET_HEIGHT_MULTI, FACET_HEIGHT_SINGLE, HIST_PX_PER_BAR, PX_PER_COLUMN, PX_PER_ROW, WindowHist,
    merge_values, rebucket_time, window_histogram,
};
use tn_model::distribution::{ColumnRow, DistResult, QUANTILE_CHOICES};
use tn_model::member_gaps::{MemberGap, gap_caveat_message};
use tn_model::resample::lod;
use tn_model::series::{Bucket, FetchResult};
use tn_model::time::{TimeRange, format_duration, iso};

use crate::app::App;
use crate::catalog_read::catalog;
use crate::dataset_store::{self, IntervalRow};
use crate::error::{AppError, Result};
use crate::panels::Panel;
use crate::show::{merge_kind, series_labels};
use crate::{companions, summary};

pub const RUG_SERIES_CAP: usize = 5;
const FIXED: &str = "a code output is fixed data: no operating profile, limit or last-week window";
const NO_RELATION: &str = "the catalog has no bounded_by, threshold_by or same_quantity relation for this metric";

type Labels = Vec<(String, Map<String, Value>)>;

fn label_of<'a>(labels: &'a Labels, sid: &str) -> Option<&'a Map<String, Value>> {
    labels.iter().find(|(s, _)| s == sid).map(|(_, l)| l)
}

fn series_name(labels: &Map<String, Value>) -> String {
    tn_model::member_gaps::series_name(labels)
}

// compute seam -------------------------------------------------------------------------------

const ANALYSIS: &[&str] = crate::show::ANALYSIS_MARKS;

/// `panel_compute.recorded`: the compute features a panel's callers opted in to, sorted.
pub fn recorded(spec: &Value) -> Vec<&'static str> {
    let marks: HashSet<&str> = spec["layers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["mark"].as_str())
        .collect();
    let truthy = |k: &str| crate::pyjson::truthy(spec.get(k));
    let mut out = vec![];
    if marks.iter().any(|m| ANALYSIS.contains(m)) {
        out.push("analysis");
    }
    if truthy("signal") {
        out.push("filter");
    }
    if truthy("marginal") {
        out.push("marginal");
    }
    if marks.len() == 1 && marks.contains("line+envelope") && !truthy("signal") && spec["overlays"]["normal"] == true {
        out.push("normal");
    }
    out.sort();
    out
}

/// `panel_compute.wanted`: the features a payload serves.
pub fn wanted(spec: &Value, requested: Option<&[String]>, marginal: bool) -> Vec<&'static str> {
    recorded(spec)
        .into_iter()
        .filter(|f| requested.is_none_or(|r| r.iter().any(|x| x == f)))
        .filter(|f| marginal || *f != "marginal")
        .collect()
}

/// `unavailable_layer`: an overlay compute would draw, with no compute attached.
fn unavailable_layer(feature: &str) -> Value {
    json!({"available": false, "reason": format!("no compute server attached: the {feature} is a compute feature")})
}

/// `unavailable_layer(feature, why)`: compute could not answer (not installed, crashed, ...).
fn unavailable_because(feature: &str, reason: &str) -> Value {
    if reason == "disabled" {
        return unavailable_layer(feature);
    }
    json!({
        "available": false,
        "reason": format!(
            "compute unavailable: the {feature} is a compute feature and {}",
            crate::error::reason_text(reason)
        ),
        "compute_reason": reason,
    })
}

/// `client.normal_wire`: the part of an operating profile the normal band reads.
pub fn normal_wire(p: Option<&Map<String, Value>>) -> Value {
    let Some(p) = p else { return Value::Null };
    let series: Vec<Value> = p
        .get("series")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|s| {
            json!({
                "labels": s.get("labels").cloned().unwrap_or_else(|| json!({})),
                "range": s.get("range").cloned().unwrap_or(Value::Null),
                "seasonal": s.get("seasonal").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    json!({
        "extremes": crate::pyjson::truthy(p.get("extremes")),
        "stale": crate::pyjson::truthy(p.get("stale")),
        "series": series,
    })
}

/// `RemotePanelCompute.normal`: the band when on; switched off, only whether it can be (its
/// profile is computed when it is switched on, not before).
fn normal_band(app: &App, meta: &DatasetMeta, series: &[Value], step_ms: i64, on: bool) -> Result<Value> {
    let profile = crate::profiles::cached(app, &meta.source, &meta.expr)?;
    if !on && profile.is_none() {
        return Ok(json!({"available": true, "label": "normal range (computed when switched on)"}));
    }
    let window = profile
        .as_ref()
        .and_then(|p| p.get("window_ms"))
        .and_then(Value::as_i64)
        .map(format_duration)
        .unwrap_or_default();
    let args = json!({
        "series": series, "step_ms": step_ms, "window": window, "profile": normal_wire(profile.as_ref()),
    });
    Ok(app
        .compute_call(crate::compute::Request::new(
            "panel.normal",
            vec![],
            args,
            "normal band",
        ))?
        .0)
}

/// `RemotePanelCompute.filter`: the filtered/raw views of a panel drawn from filter().
fn filter_payload(
    app: &App,
    panel: &Panel,
    meta: &DatasetMeta,
    width_px: i64,
    labels: &Labels,
) -> Result<Map<String, Value>> {
    if panel.spec.get("signal").is_none_or(|s| !crate::pyjson::truthy(Some(s)))
        || panel.dataset_ids.len() < 2
        || meta.derived.as_ref().is_none_or(|d| !crate::pyjson::truthy(Some(d)))
    {
        return Ok(Map::new());
    }
    let labels: Map<String, Value> = labels
        .iter()
        .map(|(k, v)| (k.clone(), Value::Object(v.clone())))
        .collect();
    let args = json!({"panel": panel.to_json(), "dataset": meta.id, "width_px": width_px, "labels": labels});
    let v = app
        .compute_call(crate::compute::Request::new(
            "panel.filter",
            panel.dataset_ids[..2].to_vec(),
            args,
            "filter",
        ))?
        .0;
    Ok(match v {
        Value::Object(m) => m,
        _ => Map::new(),
    })
}

/// `RemotePanelCompute.marginal`: the marginal histogram beside a panel, when it has one.
pub fn marginal_payload(app: &App, panel: &Panel, spec: &ChartSpec, meta: &DatasetMeta) -> Result<Value> {
    let Some(m) = &spec.marginal else {
        return Ok(Value::Null);
    };
    let Some(r) = spec.references.get(m.reference.as_str()) else {
        return Ok(Value::Null);
    };
    let mut inputs = vec![meta.id.clone(), r.series.clone()];
    inputs.extend(r.dist.clone());
    inputs.extend(r.dist_current.clone());
    let args = json!({"spec": panel.spec, "dataset": meta.id});
    Ok(app
        .compute_call(crate::compute::Request::new("panel.marginal", inputs, args, "marginal"))?
        .0)
}

// payload pieces -----------------------------------------------------------------------------

/// `series_payload`: per series id, labels, avg, min, max, count (lo, hi), ts.
pub fn series_payload(table: &[Bucket], labels: &Labels, interval: Option<&[IntervalRow]>) -> Result<Vec<Value>> {
    if let Some(iv) = interval {
        let same = iv.len() == table.len() && iv.iter().zip(table).all(|(r, b)| r.1 == b.series_id && r.0 == b.ts_ms);
        if !same {
            return Err(AppError::invalid(
                "the declared interval does not line up with the dataset rows",
            ));
        }
    }
    let mut order: Vec<&str> = vec![];
    let mut rows: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, b) in table.iter().enumerate() {
        let e = rows.entry(b.series_id.as_str()).or_default();
        if e.is_empty() {
            order.push(b.series_id.as_str());
        }
        e.push(i);
    }
    Ok(order
        .into_iter()
        .map(|sid| {
            let ix = &rows[sid];
            let mut m = Map::new();
            m.insert("id".into(), json!(sid));
            m.insert(
                "labels".into(),
                Value::Object(label_of(labels, sid).cloned().unwrap_or_default()),
            );
            m.insert(
                "avg".into(),
                json!(ix.iter().map(|&i| table[i].avg).collect::<Vec<_>>()),
            );
            m.insert(
                "min".into(),
                json!(ix.iter().map(|&i| table[i].min).collect::<Vec<_>>()),
            );
            m.insert(
                "max".into(),
                json!(ix.iter().map(|&i| table[i].max).collect::<Vec<_>>()),
            );
            m.insert(
                "count".into(),
                json!(ix.iter().map(|&i| table[i].count).collect::<Vec<_>>()),
            );
            if let Some(iv) = interval {
                m.insert("lo".into(), json!(ix.iter().map(|&i| iv[i].2).collect::<Vec<_>>()));
                m.insert("hi".into(), json!(ix.iter().map(|&i| iv[i].3).collect::<Vec<_>>()));
            }
            m.insert(
                "ts".into(),
                json!(ix.iter().map(|&i| table[i].ts_ms).collect::<Vec<_>>()),
            );
            Value::Object(m)
        })
        .collect())
}

const WORST_FIRST: [u8; 4] = [
    State::Unknown as u8,
    State::Empty as u8,
    State::Partial as u8,
    State::Absent as u8,
];

fn worst_rank(states: &[u8]) -> usize {
    WORST_FIRST
        .iter()
        .position(|w| states.contains(w))
        .unwrap_or(WORST_FIRST.len())
}

/// `state_payload`: bucket_state of the series with any non-OK bucket, worst first, then id.
pub fn state_payload(states: &[StateRow]) -> Vec<Value> {
    let bad: HashSet<&str> = states
        .iter()
        .filter(|r| r.state != State::Ok as u8)
        .map(|r| r.series_id.as_str())
        .collect();
    let mut rows: Vec<&StateRow> = states.iter().filter(|r| bad.contains(r.series_id.as_str())).collect();
    rows.sort_by_key(|r| r.ts_ms);
    let mut order: Vec<&str> = vec![];
    let mut groups: HashMap<&str, Vec<&StateRow>> = HashMap::new();
    for r in rows {
        let e = groups.entry(r.series_id.as_str()).or_default();
        if e.is_empty() {
            order.push(r.series_id.as_str());
        }
        e.push(r);
    }
    let mut out: Vec<(usize, String, Value)> = order
        .into_iter()
        .map(|sid| {
            let g = &groups[sid];
            let st: Vec<u8> = g.iter().map(|r| r.state).collect();
            (
                worst_rank(&st),
                sid.to_string(),
                json!({
                    "id": sid,
                    "ts": g.iter().map(|r| r.ts_ms).collect::<Vec<_>>(),
                    "state": st,
                    "observed": g.iter().map(|r| r.observed).collect::<Vec<_>>(),
                    "expected": g.iter().map(|r| r.expected).collect::<Vec<_>>(),
                    "flags": g.iter().map(|r| r.flags).collect::<Vec<_>>(),
                }),
            )
        })
        .collect();
    out.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    out.into_iter().map(|r| r.2).collect()
}

/// `rug_payload`: the series the rug draws (capped) and how many more were left out.
pub fn rug_payload(states: &[StateRow]) -> (Vec<Value>, usize) {
    let rows = state_payload(states);
    let more = rows.len().saturating_sub(RUG_SERIES_CAP);
    (rows.into_iter().take(RUG_SERIES_CAP).collect(), more)
}

/// `_type_caution`.
fn panel_type_caution(app: &App, panel: &Panel, meta: &DatasetMeta, merge: &str) -> TypeCaution {
    if meta.query_language == "es_dsl" {
        return TypeCaution {
            undetermined: false,
            basis: "fixed by the Elasticsearch form".into(),
            mergeable: true,
        };
    }
    let asserted = panel.spec["y"]["asserted_type"]["type"].as_str();
    let lookup = |m: &str| catalog().facts(app, &meta.source, m);
    let code = meta.code_node();
    type_caution(
        asserted,
        &meta.representation,
        if code.is_some() { None } else { Some(&meta.expr) },
        merge,
        Some(&lookup),
    )
}

/// `code_outputs.code_caveat`: where a code output's data came from and what that rules out.
fn code_caveat(meta: &DatasetMeta, node: &str) -> Caveat {
    let parents = if meta.parents.is_empty() {
        "no input datasets".to_string()
    } else {
        meta.parents.join(", ")
    };
    let origin = if node == crate::plot::INLINE_NODE && !meta.parents.is_empty() {
        format!(
            "Values of table {parents}, drawn as stored: an illustration, not a source query \
             (cite the table's cells as statistics)."
        )
    } else if node == crate::plot::INLINE_NODE {
        "Data supplied by Claude, not queried from a source.".to_string()
    } else {
        let output = meta.producer.as_ref().map_or(Value::Null, |p| p["output"].clone());
        format!(
            "Produced by code node {node} (output {}) from {parents}.",
            crate::pyjson::py_repr(&output)
        )
    };
    caveat(
        "code_output",
        Severity::Info,
        format!("{origin} Fixed data: never re-queried; no operating profile, reference windows or catalog context."),
        None,
        &format!("code:{node}"),
    )
}

fn caveat(code: &str, severity: Severity, message: String, where_: Option<Where>, source: &str) -> Caveat {
    Caveat {
        code: code.into(),
        severity,
        message,
        where_,
        source: source.into(),
    }
}

/// `interval_note` of the stored provenance dict.
fn interval_note(p: &Value) -> Option<Caveat> {
    let o = p.as_object().filter(|o| !o.is_empty())?;
    let every = crate::pyjson::py_str(o.get("series_interval").unwrap_or(&Value::Null));
    let why = crate::pyjson::py_str(o.get("why").unwrap_or(&Value::Null));
    let msg = if o.get("basis").and_then(Value::as_str) == Some("metrics") {
        let metrics: Vec<String> = o
            .get("by_metric")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(m, v)| format!("{m} {}", crate::pyjson::py_str(v)))
            .collect();
        format!("Read at a {every} series interval, {why}: {}.", metrics.join("; "))
    } else {
        format!("Read at a {every} series interval, {why}.")
    };
    Some(caveat("series_interval", Severity::Info, msg, None, "validator"))
}

fn member_gap(g: &Value) -> Option<MemberGap> {
    let a = g.as_array()?;
    Some(MemberGap {
        member: a.first()?.as_str()?.to_string(),
        start_ms: a.get(1)?.as_i64()?,
        end_ms: a.get(2)?.as_i64()?,
        reporting: a.get(3)?.as_i64()?,
        total: a.get(4)?.as_i64()?,
    })
}

/// `reference_series`: a reference dataset moved onto the panel's grid at its resolution.
fn reference_series(
    app: &App,
    series_id: &str,
    shift_ms: i64,
    meta: &DatasetMeta,
    width_px: i64,
    keep: Option<&[String]>,
) -> Result<Vec<Value>> {
    let (_, rres) = dataset_store::get(app, series_id)?;
    let mut table = shifted(&rres.buckets, shift_ms);
    if meta.representation != "quantile" {
        let rng = TimeRange {
            start_ms: meta.start_ms,
            end_ms: meta.end_ms,
        };
        table = lod(&table, meta.step_ms, &rng, width_px, &merge_kind(meta)?)?.0;
    }
    if let Some(k) = keep {
        table = fold(&table, k);
    }
    let mut order: Vec<&str> = vec![];
    let mut groups: HashMap<&str, Vec<&Bucket>> = HashMap::new();
    for b in &table {
        let e = groups.entry(b.series_id.as_str()).or_default();
        if e.is_empty() {
            order.push(b.series_id.as_str());
        }
        e.push(b);
    }
    Ok(order
        .into_iter()
        .map(|sid| {
            let g = &groups[sid];
            json!({
                "id": sid,
                "ts": g.iter().map(|b| b.ts_ms).collect::<Vec<_>>(),
                "avg": g.iter().map(|b| b.avg).collect::<Vec<_>>(),
                "count": g.iter().map(|b| b.count).collect::<Vec<_>>(),
            })
        })
        .collect())
}

fn kept(spec: &Value) -> Option<Vec<String>> {
    let top = spec["layers"][0]
        .get("top")
        .filter(|t| crate::pyjson::truthy(Some(t)))?;
    Some(
        top["keep"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(String::from))
            .collect(),
    )
}

/// `index_payload`: the indexed y view's baselines, else None.
fn index_payload(
    app: &App,
    spec: &ChartSpec,
    raw: &Value,
    meta: &DatasetMeta,
    result: &FetchResult,
    width_px: i64,
) -> Result<Value> {
    let v = &raw["y"]["selected"];
    if v["mode"] != "indexed" {
        return Ok(Value::Null);
    }
    let keep = kept(raw);
    let baseline = v["baseline"].as_str().unwrap_or_default();
    if baseline == "window" {
        let (a, b) = (iso(meta.start_ms - meta.step_ms), iso(meta.end_ms));
        let cut = match (&keep, others_baseline("window")) {
            (Some(_), Some(t)) => format!("; {t}"),
            _ => String::new(),
        };
        let buckets = match &keep {
            Some(k) => fold(&result.buckets, k),
            None => result.buckets.clone(),
        };
        let values: Map<String, Value> = window_baselines(&buckets)
            .into_iter()
            .map(|(k, v)| (k, json!(v)))
            .collect();
        return Ok(json!({
            "baseline": "window",
            "label": format!("1 = each series' mean over {}–{}Z{cut}", &a[11..16], &b[11..16]),
            "values": values,
        }));
    }
    let Some(r) = spec.references.get(baseline) else {
        return Ok(json!({"baseline": baseline, "label": "", "refused": format!("no {baseline} reference fetched")}));
    };
    let series = reference_series(app, &r.series, r.shift_ms, meta, width_px, keep.as_deref())?;
    let when = if r.mode.as_str() == "week" {
        "last week"
    } else {
        "in the previous time range"
    };
    let cut = match (&keep, others_baseline("reference")) {
        (Some(_), Some(t)) => format!("; {t}"),
        _ => String::new(),
    };
    Ok(json!({
        "baseline": baseline,
        "label": format!("1 = the same series {when} (point by point{cut})"),
        "series": series,
    }))
}

/// `limit_payload`: the panel's context lines with their provenance, or why there are none.
fn limit_payload(app: &App, spec: &ChartSpec, meta: &DatasetMeta, width_px: i64) -> Result<Value> {
    let ctx = spec.y.context.as_ref();
    let Some(ctx) = ctx.filter(|c| !c.lines.is_empty()) else {
        let why = ctx.into_iter().flat_map(|c| c.notes.iter()).find_map(|n| {
            (n.starts_with("limit_unavailable") || n.starts_with("context_unavailable"))
                .then(|| n.split_once(": ").map_or(n.as_str(), |(_, r)| r).to_string())
        });
        return Ok(json!({"available": false, "reason": why.unwrap_or_else(|| NO_RELATION.to_string())}));
    };
    let mut lines = vec![];
    for ln in &ctx.lines {
        let label = ln.label.clone().unwrap_or_else(|| {
            if ln.kind.as_str() == "limit" {
                format!("limit {}", ln.metric)
            } else {
                ln.metric.clone()
            }
        });
        let mut out = json!({
            "kind": ln.kind.as_str(), "metric": ln.metric, "label": label, "hi": ln.hi,
            "tone": ln.tone.map(|t| t.as_str()), "value": ln.value, "origin": ln.origin,
            "confidence": ln.confidence, "basis": ln.basis,
        });
        if let Some(d) = &ln.dataset {
            let (lmeta, res) = dataset_store::get(app, d)?;
            let rng = TimeRange {
                start_ms: meta.start_ms,
                end_ms: meta.end_ms,
            };
            let (table, _) = lod(&res.buckets, meta.step_ms, &rng, width_px, &merge_kind(&lmeta)?)?;
            out["series"] = json!(series_payload(&table, &series_labels(&res.series), None)?);
        }
        lines.push(out);
    }
    Ok(json!({"available": true, "lines": lines}))
}

/// `without_data`: an overlay layer as availability only.
fn without_data(layer: &Value) -> Value {
    let Some(o) = layer.as_object() else {
        return layer.clone();
    };
    let mut out: Map<String, Value> = o
        .iter()
        .filter(|(k, _)| *k != "series" && *k != "unmatched")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if let Some(Value::Array(lines)) = out.get("lines").cloned() {
        let stripped: Vec<Value> = lines
            .iter()
            .map(|ln| match ln.as_object() {
                Some(m) => Value::Object(
                    m.iter()
                        .filter(|(k, _)| *k != "series")
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                ),
                None => ln.clone(),
            })
            .collect();
        out.insert("lines".into(), Value::Array(stripped));
    }
    Value::Object(out)
}

/// `_overlays`: normal band, limit line and last-week ghost; data only for the ones on.
#[allow(clippy::too_many_arguments)]
fn overlays(
    app: &App,
    spec: &ChartSpec,
    raw: &Value,
    meta: &DatasetMeta,
    series: &[Value],
    step_ms: i64,
    width_px: i64,
    normal_on: bool,
) -> Result<Value> {
    if spec.layers.iter().any(|l| l.mark != Mark::LineEnvelope) || spec.signal.is_some() {
        return Ok(json!({}));
    }
    let ov = &spec.overlays;
    let flags = raw["overlays"].clone();
    if meta.code_node().is_some() {
        let off = json!({"available": false, "reason": FIXED});
        return Ok(json!({
            "flags": flags, "normal": off, "limit": off,
            "ghost": {"available": false, "reason": FIXED, "loaded": false, "label": "last week"},
        }));
    }
    let normal = if !app.compute.enabled() {
        unavailable_layer("normal band")
    } else {
        match normal_band(app, meta, series, step_ms, normal_on) {
            Ok(v) => v,
            Err(AppError::ComputeUnavailable { reason, .. }) => unavailable_because("normal band", &reason),
            Err(e) => return Err(e),
        }
    };
    let limit = limit_payload(app, spec, meta, width_px)?;
    let ghost = if ov.ghost {
        match spec.references.get("week") {
            None => json!({"available": true, "loaded": false, "label": "last week"}),
            Some(r) => json!({
                "available": true,
                "loaded": true,
                "label": if r.label.is_empty() { "last week".to_string() } else { r.label.clone() },
                "series": reference_series(app, &r.series, r.shift_ms, meta, width_px, kept(raw).as_deref())?,
            }),
        }
    } else {
        json!({"available": true, "loaded": spec.references.get("week").is_some(), "label": "last week"})
    };
    let mut out = json!({"flags": flags, "normal": normal, "limit": limit, "ghost": ghost});
    if !normal_on {
        out["normal"] = without_data(&out["normal"]);
    }
    if !ov.limit {
        out["limit"] = without_data(&out["limit"]);
    }
    Ok(out)
}

fn push_code(caveats: &mut Vec<String>, code: &str) {
    if !caveats.iter().any(|c| c == code) {
        caveats.push(code.to_string());
    }
}

/// `_panel_payload` for a series dataset: kind "time".
pub fn time_payload(app: &App, panel: &Panel, width_px: i64, served: &[&str]) -> Result<Map<String, Value>> {
    let dataset_id = &panel.dataset_ids[0];
    let raw = &panel.spec;
    let layer0 = &raw["layers"][0];
    let (meta, result) = dataset_store::get(app, dataset_id)?;
    let interval = dataset_store::interval(app, &meta)?;
    let merge = merge_kind(&meta)?;
    let caution = panel_type_caution(app, panel, &meta, &merge);
    let (table, effective_step) = if meta.representation == "quantile"
        || interval.is_some()
        || meta.calendar_step.is_some()
        || !caution.mergeable
    {
        (result.buckets.clone(), meta.step_ms)
    } else {
        let rng = TimeRange {
            start_ms: meta.start_ms,
            end_ms: meta.end_ms,
        };
        lod(&result.buckets, meta.step_ms, &rng, width_px, &merge)?
    };
    let labels = series_labels(&result.series);
    let mut series = series_payload(&table, &labels, interval.as_deref())?;
    let top = layer0.get("top").filter(|t| crate::pyjson::truthy(Some(t)));
    let strings = |v: &Value| -> Vec<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(String::from))
            .collect()
    };
    if let Some(t) = top {
        series = split(&series, &strings(&t["keep"]), &strings(&t["others"]));
    }
    let bundle = companions::dataset_bundle(app, &meta, &result)?;
    let summary = summary::time_summary(app, &meta, &result, app.now_ms(), Some(&bundle))?;
    let mut caveats: Vec<String> = strings(summary.get("caveats").unwrap_or(&Value::Null));
    let mut located: Vec<Caveat> = bundle.caveats.clone();
    if let Some(note) = meta.series_interval.as_ref().and_then(interval_note) {
        located.push(note);
    }
    for g in meta.member_gaps.iter().filter_map(member_gap) {
        located.push(caveat(
            tn_model::member_gaps::CODE,
            Severity::Warn,
            gap_caveat_message(&g),
            Some(Where {
                spans: Some(vec![(g.start_ms, g.end_ms)]),
                series: None,
            }),
            tn_model::member_gaps::SOURCE,
        ));
    }
    if let Some(node) = meta.code_node() {
        located.push(code_caveat(&meta, &node));
    }
    if caution.undetermined {
        let rises = only_rises(series.iter().map(|s| {
            s["avg"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|v| v.as_f64())
                .collect::<Vec<_>>()
        }));
        for (code, message) in caution_messages(&caution, rises, meta.supplied()) {
            located.push(caveat(&code, Severity::Info, message, None, "cautious"));
        }
    }
    if let Some(t) = top {
        located.push(caveat(
            "series_cut",
            Severity::Info,
            format!("{}.", crate::pyjson::py_str(&t["note"])),
            None,
            "validator",
        ));
    }
    let (mut state_rows, mut state_more) = (vec![], 0usize);
    if let Some(states) = &bundle.bucket_state {
        let names: HashMap<String, String> = labels.iter().map(|(sid, lb)| (sid.clone(), series_name(lb))).collect();
        if !meta.coverage_by_presence() {
            located.extend(interval_caveats(states, &names, meta.step_ms, meta.resolution_ms));
        }
        let states = if effective_step != meta.step_ms {
            coarsen(states, effective_step)
        } else {
            states.clone()
        };
        located.extend(from_bucket_state(&states, &names, effective_step, &meta.failed()));
        (state_rows, state_more) = rug_payload(&states);
    }
    let failed = meta.failed();
    if !failed.is_empty() && !located.iter().any(|c| c.code == "untrusted_data") {
        let mut stamps: Vec<i64> = vec![];
        let mut reasons: Vec<String> = vec![];
        for f in &failed {
            let g = grid(f.start_ms.max(meta.start_ms), f.end_ms.min(meta.end_ms), meta.step_ms);
            if !g.is_empty() {
                stamps.extend(g);
                reasons.push(f.reason.clone());
            }
        }
        stamps.sort();
        stamps.dedup();
        reasons.sort();
        reasons.dedup();
        let spans = runs(&stamps, meta.step_ms);
        if !spans.is_empty() {
            let total = format_duration(spans.iter().map(|(a, b)| b - a).sum());
            located.push(caveat(
                "untrusted_data",
                Severity::Warn,
                format!("Data unknown for {total} ({}).", reasons.join("; ")),
                Some(Where {
                    spans: Some(spans),
                    series: None,
                }),
                "bucket_state",
            ));
        }
    }
    if located.iter().any(|c| c.code == "missing_data") {
        caveats.retain(|c| c != "gaps");
    }
    for c in &located {
        if c.severity != Severity::Info {
            push_code(&mut caveats, &c.code);
        }
    }
    let spec = ChartSpec::model_validate(raw).map_err(|e| AppError::Internal(e.to_string()))?;
    let mut extra = Map::new();
    if served.contains(&"filter") && app.compute.enabled() {
        extra = filter_payload(app, panel, &meta, width_px, &labels)?;
    }
    if !extra.is_empty() {
        caveats.push("filtered".into());
    }
    let mut margin = Value::Null;
    if served.contains(&"marginal") && app.compute.enabled() {
        margin = marginal_payload(app, panel, &spec, &meta)?;
    }
    let normal_on = served.contains(&"normal");
    let ov = overlays(app, &spec, raw, &meta, &series, effective_step, width_px, normal_on)?;
    if top.is_some() && normal_on && ov["normal"]["available"] == true && ov["flags"]["normal"] == true {
        located.push(caveat(
            "others_no_normal",
            Severity::Info,
            NO_NORMAL.into(),
            None,
            "validator",
        ));
    }
    let mut out = extra;
    out.insert("kind".into(), json!("time"));
    out.insert("marginal".into(), margin);
    out.insert(
        "index".into(),
        index_payload(app, &spec, raw, &meta, &result, width_px)?,
    );
    out.insert("overlays".into(), ov);
    out.insert("panel".into(), panel.to_json());
    out.insert("dataset".into(), meta.to_json());
    out.insert("effective_step_ms".into(), json!(effective_step));
    out.insert("series".into(), json!(series));
    out.insert("bucket_state".into(), json!(state_rows));
    out.insert("bucket_state_more".into(), json!(state_more));
    out.insert(
        "located".into(),
        json!(located.iter().map(Caveat::to_json).collect::<Vec<_>>()),
    );
    out.insert("caveats".into(), json!(caveats));
    Ok(out)
}

// distributions ------------------------------------------------------------------------------

/// `column_states`: distribution columns as presence buckets (a returned column is observed).
fn column_states(meta: &DatasetMeta, dist: &DistResult) -> Result<Vec<StateRow>> {
    let cols: Vec<Bucket> = dist
        .columns
        .iter()
        .map(|c| Bucket {
            ts_ms: c.ts_ms,
            series_id: c.series_id.clone(),
            avg: Some(c.n),
            min: Some(c.n),
            max: Some(c.n),
            count: Some(1),
        })
        .collect();
    let ids: Vec<String> = dist.series.iter().map(|s| s.series_id.clone()).collect();
    let mut o = ComputeOptions::new(meta.start_ms, meta.end_ms, meta.step_ms, meta.step_ms, Mode::Presence);
    o.failed = meta.failed();
    Ok(compute(&cols, &ids, &o)?)
}

fn window_json(h: &WindowHist) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("start_ms".into(), json!(h.start_ms));
    m.insert("end_ms".into(), json!(h.end_ms));
    m.insert("n".into(), json!(h.n));
    m.insert("columns".into(), json!(h.columns));
    m.insert("lo".into(), json!(h.lo));
    m.insert("hi".into(), json!(h.hi));
    m.insert("c".into(), json!(h.c));
    m
}

fn empty_window(start_ms: i64, end_ms: i64) -> WindowHist {
    WindowHist {
        start_ms,
        end_ms,
        n: 0.0,
        columns: 0,
        lo: vec![],
        hi: vec![],
        c: vec![],
    }
}

/// `histogram_panel_data`: per series and window, the merged bars (and source buckets).
fn histogram_panel_data(
    panel: &Panel,
    meta: &DatasetMeta,
    dist: &DistResult,
    labels: &Labels,
    mut caveats: Vec<String>,
    width_px: i64,
) -> Result<Map<String, Value>> {
    let layer = &panel.spec["layers"][0];
    let raw = &dist.rows;
    let (rows, value_merge) = merge_values(raw, &dist.scheme, 4.max(width_px.div_euclid(HIST_PX_PER_BAR)))?;
    let cols = &dist.columns;
    let states = column_states(meta, dist)?;
    let windows: Vec<(i64, i64, Value)> = layer["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|w| {
            (
                w["start_ms"].as_i64().unwrap_or(0),
                w["end_ms"].as_i64().unwrap_or(0),
                w["label"].clone(),
            )
        })
        .collect();
    let hists = |frame: &[tn_model::distribution::DistRow]| -> Vec<Vec<(String, WindowHist)>> {
        windows
            .iter()
            .map(|(a, b, _)| window_histogram(frame, cols, meta.step_ms, *a, *b))
            .collect()
    };
    let merged = hists(&rows);
    let exact = (value_merge > 1).then(|| hists(raw));
    let get = |hs: &[(String, WindowHist)], sid: &str| hs.iter().find(|(s, _)| s == sid).map(|(_, h)| h.clone());
    let mut series = vec![];
    for (sid, lb) in labels {
        let mut ws = vec![];
        for (k, (a, b, label)) in windows.iter().enumerate() {
            let mut out = Map::new();
            out.insert("label".into(), label.clone());
            out.extend(window_json(
                &get(&merged[k], sid).unwrap_or_else(|| empty_window(*a, *b)),
            ));
            if let Some(ex) = &exact {
                let src = get(&ex[k], sid).unwrap_or_else(|| empty_window(*a, *b));
                out.insert("source".into(), json!({"lo": src.lo, "hi": src.hi, "c": src.c}));
            }
            let want = grid(a + 1, b + meta.step_ms - 1, meta.step_ms);
            let want_set: HashSet<i64> = want.iter().copied().collect();
            let g: Vec<&StateRow> = states
                .iter()
                .filter(|r| r.series_id == *sid && want_set.contains(&r.ts_ms))
                .collect();
            let unknown = g.iter().filter(|r| r.state == State::Unknown as u8).count();
            let absent = g
                .iter()
                .filter(|r| r.state != State::Unknown as u8 && r.observed == 0.0)
                .count();
            out.insert("expected_columns".into(), json!(want.len()));
            out.insert("unknown_columns".into(), json!(unknown));
            out.insert("unknown".into(), json!(unknown > 0));
            out.insert(
                "missing_columns".into(),
                json!(want.len() as i64 - g.len() as i64 + absent as i64),
            );
            ws.push(Value::Object(out));
        }
        series.push(json!({"id": sid, "labels": lb, "windows": ws}));
    }
    let n_min = meta.n_min.unwrap_or(0) as f64;
    let wins: Vec<&Value> = series
        .iter()
        .flat_map(|s| s["windows"].as_array().into_iter().flatten())
        .collect();
    if wins.iter().any(|w| {
        let n = w["n"].as_f64().unwrap_or(0.0);
        0.0 < n && n < n_min
    }) {
        push_code(&mut caveats, "low_count");
    }
    if wins.iter().any(|w| w["missing_columns"].as_i64().unwrap_or(0) > 0) {
        push_code(&mut caveats, "missing_data");
    }
    if wins.iter().any(|w| w["unknown"] == true) {
        push_code(&mut caveats, "untrusted_data");
    }
    let mut out = Map::new();
    out.insert("kind".into(), json!("histogram"));
    out.insert("mark".into(), layer["mark"].clone());
    out.insert("panel".into(), panel.to_json());
    out.insert("dataset".into(), meta.to_json());
    out.insert("effective_step_ms".into(), json!(meta.step_ms));
    out.insert("value_merge".into(), json!(value_merge));
    out.insert("series".into(), json!(series));
    out.insert("caveats".into(), json!(caveats));
    Ok(out)
}

/// `heatmap_panel_data`: cells, n per column, the bucket holding each quantile, the rug.
fn heatmap_panel_data(
    panel: &Panel,
    meta: &DatasetMeta,
    dist: &DistResult,
    labels: &Labels,
    caveats: Vec<String>,
    width_px: i64,
) -> Result<Map<String, Value>> {
    let mut rows = dist.rows.clone();
    let mut cols: Vec<CoverColumn> = dist
        .columns
        .iter()
        .map(|c| CoverColumn {
            ts_ms: c.ts_ms,
            series_id: c.series_id.clone(),
            n: c.n,
            cover: 1,
        })
        .collect();
    let n_cols = (meta.end_ms - meta.start_ms).div_euclid(meta.step_ms) + 1;
    let per = 1.max(width_px.div_euclid(PX_PER_COLUMN));
    let factor = 1.max((n_cols as f64 / per as f64).ceil() as i64);
    let step = meta.step_ms * factor;
    if factor > 1 {
        (rows, cols) = rebucket_time(&rows, &cols, step);
    }
    let plain: Vec<ColumnRow> = cols
        .iter()
        .map(|c| ColumnRow {
            ts_ms: c.ts_ms,
            series_id: c.series_id.clone(),
            n: c.n,
        })
        .collect();
    let bands = tn_model::quantiles::column_quantiles(&rows, &plain, &QUANTILE_CHOICES)?;
    let mut states = column_states(meta, dist)?;
    if factor > 1 {
        states = coarsen(&states, step);
    }
    let by_sid: BTreeMap<String, Value> = state_payload(&states)
        .into_iter()
        .map(|s| (s["id"].as_str().unwrap_or_default().to_string(), s))
        .collect();
    let facet_h = if labels.len() <= 1 {
        FACET_HEIGHT_SINGLE
    } else {
        FACET_HEIGHT_MULTI
    };
    let (rows, value_merge) = merge_values(&rows, &dist.scheme, 4.max(facet_h.div_euclid(PX_PER_ROW)))?;
    let mut series = vec![];
    for (sid, lb) in labels {
        let c: Vec<&CoverColumn> = cols.iter().filter(|c| c.series_id == *sid).collect();
        let r: Vec<_> = rows.iter().filter(|r| r.series_id == *sid).collect();
        let q: Map<String, Value> = bands
            .iter()
            .find(|(s, _)| s == sid)
            .map(|(_, tracks)| {
                tracks
                    .iter()
                    .map(|(k, t)| (k.clone(), json!({"ts": t.ts, "lo": t.lo, "hi": t.hi})))
                    .collect()
            })
            .unwrap_or_default();
        series.push(json!({
            "id": sid, "labels": lb,
            "ts": c.iter().map(|x| x.ts_ms).collect::<Vec<_>>(),
            "n": c.iter().map(|x| x.n).collect::<Vec<_>>(),
            "cover": c.iter().map(|x| x.cover).collect::<Vec<_>>(),
            "cells": {
                "ts": r.iter().map(|x| x.ts_ms).collect::<Vec<_>>(),
                "lo": r.iter().map(|x| x.bucket_lo).collect::<Vec<_>>(),
                "hi": r.iter().map(|x| x.bucket_hi).collect::<Vec<_>>(),
                "c": r.iter().map(|x| x.count).collect::<Vec<_>>(),
            },
            "quantiles": q,
            "state": by_sid.get(sid).cloned().unwrap_or(Value::Null),
        }));
    }
    let mut out = Map::new();
    out.insert("kind".into(), json!("heatmap"));
    out.insert("mark".into(), panel.spec["layers"][0]["mark"].clone());
    out.insert("panel".into(), panel.to_json());
    out.insert("dataset".into(), meta.to_json());
    out.insert("effective_step_ms".into(), json!(step));
    out.insert("value_merge".into(), json!(value_merge));
    out.insert("facet_height_px".into(), json!(facet_h));
    out.insert("series".into(), json!(series));
    out.insert("caveats".into(), json!(caveats));
    Ok(out)
}

/// `_distribution_panel_data`.
pub fn distribution_payload(app: &App, panel: &Panel, width_px: i64) -> Result<Map<String, Value>> {
    let (meta, dist) = dataset_store::get_distribution(app, &panel.dataset_ids[0])?;
    let summary = summary::summarize_distribution(app, &meta, &dist, app.now_ms())?;
    let caveats: Vec<String> = summary
        .get("caveats")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    let labels = series_labels(&dist.series);
    let window_marks: Vec<&str> = WINDOW_MARKS.iter().map(|m| m.as_str()).collect();
    if panel.spec["layers"][0]["mark"]
        .as_str()
        .is_some_and(|m| window_marks.contains(&m))
    {
        return histogram_panel_data(panel, &meta, &dist, &labels, caveats, width_px);
    }
    heatmap_panel_data(panel, &meta, &dist, &labels, caveats, width_px)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(ts: i64, sid: &str, state: u8) -> StateRow {
        StateRow {
            ts_ms: ts,
            series_id: sid.into(),
            observed: if state == 0 { 1.0 } else { 0.0 },
            expected: 1.0,
            state,
            flags: 0,
        }
    }

    #[test]
    fn rug_orders_worst_first() {
        let st = vec![
            row(1, "b", 0),
            row(2, "b", 2),
            row(1, "a", 0),
            row(2, "a", 1),
            row(1, "c", 0),
        ];
        let rows = state_payload(&st);
        let ids: Vec<&str> = rows.iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["b", "a"]);
        assert_eq!(rows[0]["state"], json!([0, 2]));
    }

    #[test]
    fn features_recorded() {
        let spec = json!({"layers": [{"mark": "line+envelope"}], "overlays": {"normal": true}, "marginal": {"x": 1}});
        assert_eq!(recorded(&spec), vec!["marginal", "normal"]);
        assert_eq!(wanted(&spec, None, false), vec!["normal"]);
        assert_eq!(wanted(&spec, Some(&[]), true), Vec::<&str>::new());
        assert_eq!(recorded(&json!({"layers": [{"mark": "spc"}]})), vec!["analysis"]);
    }

    #[test]
    fn series_payload_groups_in_order() {
        let b = |ts, s: &str| Bucket {
            ts_ms: ts,
            series_id: s.into(),
            avg: Some(1.0),
            min: None,
            max: None,
            count: Some(2),
        };
        let out = series_payload(&[b(1, "x"), b(2, "x"), b(1, "a")], &vec![], None).unwrap();
        assert_eq!(out[0]["id"], "x");
        assert_eq!(out[0]["ts"], json!([1, 2]));
        assert_eq!(out[1]["labels"], json!({}));
    }
}
