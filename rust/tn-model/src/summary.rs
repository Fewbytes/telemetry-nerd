//! Compact dataset summaries for Claude: statistics and caveats, never raw series (port of
//! `core/summary.py`). Pure: the bucket states come in (`states`) or are derived here from the
//! meta; the caller adds what needs the store (tn-app `summary::time_summary`).
//!
//! Polars semantics mirrored: NaN is filled to null before min/max/mean, aggregations skip
//! nulls (a sum of nothing is 0, a mean of nothing null), group sums are Kahan-compensated in
//! row order, and boolean sums count only true (a null comparison counts as neither).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Map, Value, json};

use crate::bucket_state::{Flag, State, StateRow, grid};
use crate::caveats::{
    CADENCE_OR_LOSS, LEFT_AND_REJOINED, NO_REASON, SUBQUERY_FILLS_GAPS, differing_intervals, failure_reasons, runs,
};
use crate::companions::{derive_states, expected_buckets, supplied_states};
use crate::dataset::DatasetMeta;
use crate::distribution::DistResult;
use crate::error::Result;
use crate::exprkind::min_samples;
use crate::mergekind::merge_kind;
use crate::pyjson::{format_g, round_sig};
use crate::pytext::kahan_sum;
use crate::quantiles::quantile_bucket;
use crate::series::FetchResult;
use crate::time::{format_duration, iso};

/// what to do instead of reading an empty result as "it does not exist" (bead rbz)
pub const ABSENCE_ADVICE: &str = "Absence of evidence is not evidence of absence: this metric, its label names or values may \
not be how this source reports the entity. Before saying a service or signal does not \
exist, run `entities` (which services report which metric families) and catalog_search, \
and cite them.";

pub const UNKNOWN_SPANS_CAP: usize = 10;
pub const QUANTILE_BOUNDS: [f64; 3] = [0.5, 0.9, 0.99];
pub const TOP: usize = 5;

/// What an empty result does and does not show: never a basis for "X does not exist".
pub fn absence_note(source: &str, expr: &str, rng: Option<&Value>) -> String {
    let span = match rng.and_then(Value::as_array) {
        Some(a) if a.len() == 2 => format!(
            " over {}..{}",
            crate::pyjson::py_str(&a[0]),
            crate::pyjson::py_str(&a[1])
        ),
        _ => String::new(),
    };
    format!(
        "no series matched `{expr}` in source {}{span}. {ABSENCE_ADVICE}",
        crate::pyjson::repr_str(source)
    )
}

fn round4(x: Option<f64>) -> Value {
    match x {
        None => Value::Null,
        Some(v) => json!(round_sig(v, 4)),
    }
}

fn labels_by_id(series: &[crate::series::SeriesRow]) -> HashMap<String, Map<String, Value>> {
    series.iter().map(|s| (s.series_id.clone(), s.labels_map())).collect()
}

fn labels_of(labels: &HashMap<String, Map<String, Value>>, sid: &str) -> Value {
    Value::Object(labels.get(sid).cloned().unwrap_or_default())
}

fn empty(mut base: Map<String, Value>, caveats: Vec<String>) -> Map<String, Value> {
    base.insert("series_count".into(), json!(0));
    base.insert("series".into(), json!([]));
    base.insert("more_series".into(), json!(0));
    let mut c = vec!["empty".to_string()];
    c.extend(caveats);
    base.insert("caveats".into(), json!(c));
    base
}

fn unknown_spans(meta: &DatasetMeta, df: &[StateRow]) -> Map<String, Value> {
    let failed = meta.failed();
    let mut ts: BTreeSet<i64> = BTreeSet::new();
    for f in &failed {
        ts.extend(grid(
            f.start_ms.max(meta.start_ms),
            f.end_ms.min(meta.end_ms),
            meta.step_ms,
        ));
    }
    let mut filled: BTreeSet<i64> = BTreeSet::new();
    let mut cadence: BTreeSet<i64> = BTreeSet::new();
    for r in df.iter().filter(|r| r.state == State::Unknown as u8) {
        ts.insert(r.ts_ms);
        if r.flags & Flag::SOURCE_FILLED != 0 {
            filled.insert(r.ts_ms);
        }
        if r.flags & Flag::CADENCE != 0 {
            cadence.insert(r.ts_ms);
        }
    }
    let all: Vec<i64> = ts.into_iter().collect();
    let spans = runs(&all, meta.step_ms);
    let why = |a: i64, b: i64| -> String {
        let inside = grid(a + 1, b, meta.step_ms);
        let mut found: BTreeSet<String> = failure_reasons(&failed, &inside, meta.step_ms).into_iter().collect();
        if inside.iter().any(|t| filled.contains(t)) {
            found.insert(SUBQUERY_FILLS_GAPS.into());
        }
        if inside.iter().any(|t| cadence.contains(t)) {
            found.insert(CADENCE_OR_LOSS.into());
        }
        if found.is_empty() {
            NO_REASON.to_string()
        } else {
            found.into_iter().collect::<Vec<_>>().join("; ")
        }
    };
    let mut out = Map::new();
    out.insert(
        "unknown_spans".into(),
        Value::Array(
            spans
                .iter()
                .take(UNKNOWN_SPANS_CAP)
                .map(|&(a, b)| json!([iso(a), iso(b), why(a, b)]))
                .collect(),
        ),
    );
    out.insert(
        "unknown_spans_more".into(),
        json!(spans.len().saturating_sub(UNKNOWN_SPANS_CAP)),
    );
    out
}

fn silent_members(
    meta: &DatasetMeta,
    df: &[StateRow],
    labels: &HashMap<String, Map<String, Value>>,
    top: usize,
) -> Map<String, Value> {
    let mut per: BTreeMap<&str, (i64, Vec<i64>)> = BTreeMap::new();
    for r in df.iter().filter(|r| r.state == State::Empty as u8) {
        let e = per.entry(r.series_id.as_str()).or_default();
        e.0 += 1;
        if r.flags & Flag::LEFT_AND_REJOINED != 0 {
            e.1.push(r.ts_ms);
        }
    }
    let mut out = Map::new();
    if per.is_empty() {
        return out;
    }
    let mut rows: Vec<(&str, (i64, Vec<i64>))> = per.into_iter().collect();
    rows.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(b.0)));
    let members: Vec<Value> = rows
        .iter()
        .take(top)
        .map(|(sid, (n, rejoin))| {
            let mut m = Map::new();
            m.insert("labels".into(), labels_of(labels, sid));
            m.insert("silent_for".into(), json!(format_duration(n * meta.step_ms)));
            if !rejoin.is_empty() {
                let spans: Vec<Value> = runs(rejoin, meta.step_ms)
                    .iter()
                    .map(|&(a, b)| json!([iso(a), iso(b)]))
                    .collect();
                m.insert("left_and_rejoined".into(), Value::Array(spans));
            }
            Value::Object(m)
        })
        .collect();
    out.insert("silent_members".into(), Value::Array(members));
    out.insert("silent_more".into(), json!(rows.len().saturating_sub(top)));
    out
}

/// The states `summarize` judges coverage from when none are given.
pub fn default_states(meta: &DatasetMeta, result: &FetchResult) -> Result<Vec<StateRow>> {
    if meta.supplied() && meta.derived.is_none() {
        supplied_states(meta, result)
    } else if meta.code_node().is_some() && meta.calendar_step.is_none() {
        Ok(vec![])
    } else {
        derive_states(meta, result)
    }
}

/// Per series: observed/expected share, total missing, longest gap.
fn coverage(meta: &DatasetMeta, df: &[StateRow]) -> HashMap<String, Value> {
    let mut groups: BTreeMap<&str, Vec<&StateRow>> = BTreeMap::new();
    for r in df {
        groups.entry(r.series_id.as_str()).or_default().push(r);
    }
    let absent = State::Absent as u8;
    let unknown = State::Unknown as u8;
    let bad = [State::Empty as u8, State::Partial as u8];
    let mut out = HashMap::new();
    for (sid, g) in groups {
        let alive: Vec<&&StateRow> = g.iter().filter(|r| r.state != absent && r.state != unknown).collect();
        let exp = kahan_sum(alive.iter().map(|r| r.expected));
        let gap_ts: Vec<i64> = alive
            .iter()
            .filter(|r| bad.contains(&r.state))
            .map(|r| r.ts_ms)
            .collect();
        let gaps = runs(&gap_ts, meta.step_ms);
        let longest = gaps.iter().map(|(a, b)| b - a).max().unwrap_or(0);
        if g.iter().any(|r| r.flags & Flag::SOURCE_FILLED != 0) {
            out.insert(
                sid.to_string(),
                json!({"pct": null, "missing": null, "longest_gap": null}),
            );
            continue;
        }
        let unjudged = exp == 0.0 && g.iter().any(|r| r.state == unknown);
        let pct = if unjudged {
            Value::Null
        } else if exp != 0.0 {
            let share = kahan_sum(alive.iter().map(|r| r.observed)) / exp;
            round4(Some(if share < 1.0 { share } else { 1.0 }))
        } else {
            round4(Some(0.0))
        };
        let missing = if gaps.is_empty() {
            "0s".to_string()
        } else {
            format_duration(gaps.iter().map(|(a, b)| b - a).sum())
        };
        let mut m = Map::new();
        m.insert("pct".into(), pct);
        m.insert("missing".into(), json!(missing));
        m.insert(
            "longest_gap".into(),
            if longest != 0 {
                json!(format_duration(longest))
            } else {
                Value::Null
            },
        );
        out.insert(sid.to_string(), Value::Object(m));
    }
    out
}

fn coverage_caveats(meta: &DatasetMeta, df: &[StateRow], unknown: &Map<String, Value>, caveats: &mut Vec<String>) {
    if unknown
        .get("unknown_spans")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
    {
        caveats.push("untrusted_data".into());
    }
    if df.iter().any(|r| r.flags & Flag::SOURCE_FILLED != 0) {
        caveats.push("unobservable_counts".into());
    }
    if df
        .iter()
        .any(|r| r.flags & Flag::POST_GAP != 0 && r.state != State::Unknown as u8)
    {
        caveats.push("post_gap_spike".into());
    }
    if df
        .iter()
        .any(|r| r.state == State::Partial as u8 || r.state == State::Empty as u8)
    {
        caveats.push("missing_data".into());
    }
    if df.iter().any(|r| r.flags & Flag::LEFT_AND_REJOINED != 0) {
        caveats.push(LEFT_AND_REJOINED.into());
    }
    if !meta.coverage_by_presence() {
        if !differing_intervals(df, meta.step_ms, meta.resolution_ms).is_empty() {
            caveats.push("interval_differs".into());
        }
        if df.iter().any(|r| r.flags & Flag::INTERVAL_CHANGE != 0) {
            caveats.push("interval_change".into());
        }
    }
}

/// What a code output's summary adds: the producer, its inputs, declared unit/uncertainty.
pub fn produced_by(meta: &DatasetMeta) -> Map<String, Value> {
    let mut out = Map::new();
    if meta.code_node().is_none() {
        return out;
    }
    let p = meta.producer.clone().unwrap_or(json!({}));
    out.insert(
        "produced_by".into(),
        json!({
            "code_node": p.get("node").cloned().unwrap_or(Value::Null),
            "output": p.get("output").cloned().unwrap_or(Value::Null),
            "parents": meta.parents,
        }),
    );
    out.insert("unit".into(), json!(meta.unit));
    out.insert("uncertainty".into(), meta.uncertainty.clone().unwrap_or(Value::Null));
    out
}

fn base_caveats(meta: &DatasetMeta, now_ms: i64, settle_ms: i64) -> Vec<String> {
    let mut caveats = vec![];
    if meta.step_ms < meta.resolution_ms {
        caveats.push("fake_resolution".into());
    }
    if meta.end_ms > now_ms - settle_ms && !meta.supplied() {
        caveats.push("settling".into());
    }
    caveats
}

fn extend_unique(caveats: &mut Vec<String>, more: &[String]) {
    // `caveats += [c for c in more if c not in caveats]`: judged against the list before
    let before = caveats.clone();
    for c in more {
        if !before.contains(c) {
            caveats.push(c.clone());
        }
    }
}

/// The merge kind of a stored dataset (`DatasetMeta.merge_kind`).
pub fn meta_merge_kind(meta: &DatasetMeta) -> Result<&'static str> {
    if meta.representation == "quantile" {
        return Ok("quantile");
    }
    if meta.code_node().is_some() || meta.query_language != "promql" {
        return Ok("sample_mean");
    }
    merge_kind(&meta.expr, meta.step_ms, meta.resolution_ms)
}

/// Polars' descending float order with nulls last.
fn desc_nulls_last(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => y.partial_cmp(&x).unwrap_or(Ordering::Equal),
    }
}

fn nan_null(v: Option<f64>) -> Option<f64> {
    v.filter(|x| !x.is_nan())
}

fn fmin(acc: Option<f64>, v: Option<f64>) -> Option<f64> {
    match (acc, v) {
        (a, None) => a,
        (None, b) => b,
        (Some(a), Some(b)) => Some(if b < a { b } else { a }),
    }
}

fn fmax(acc: Option<f64>, v: Option<f64>) -> Option<f64> {
    match (acc, v) {
        (a, None) => a,
        (None, b) => b,
        (Some(a), Some(b)) => Some(if b > a { b } else { a }),
    }
}

/// `summarize`: the summary of a series dataset. `states`: the bundle's bucket states (None:
/// derived from the meta as Python's `_coverage` does).
pub fn summarize(
    meta: &DatasetMeta,
    result: &FetchResult,
    now_ms: i64,
    settle_ms: i64,
    top: usize,
    states: Option<&[StateRow]>,
) -> Result<Map<String, Value>> {
    let mut caveats = base_caveats(meta, now_ms, settle_ms);
    if meta.partial > 0 {
        caveats.push("partial".into());
    }
    extend_unique(&mut caveats, &meta.source_caveats);
    let mut base = Map::new();
    base.insert("dataset".into(), json!(meta.id));
    base.insert("expr".into(), json!(meta.expr));
    base.insert("range".into(), json!([iso(meta.start_ms), iso(meta.end_ms)]));
    base.insert("step".into(), json!(meta.step_label()));
    base.insert("representation".into(), json!(meta.representation));
    base.extend(produced_by(meta));
    if meta.representation == "quantile" {
        base.insert("quantile".into(), json!(meta.quantile));
        base.insert("n_min".into(), json!(meta.n_min));
    }
    if crate::pyjson::truthy(meta.series_interval.as_ref()) {
        base.insert(
            "series_interval".into(),
            meta.series_interval.clone().unwrap_or(Value::Null),
        );
    }
    let labels = labels_by_id(&result.series);
    let owned;
    let df: &[StateRow] = match states {
        Some(s) => s,
        None => {
            owned = default_states(meta, result)?;
            &owned
        }
    };
    let cov = coverage(meta, df);
    let unknown = unknown_spans(meta, df);
    base.extend(unknown.clone());
    base.extend(silent_members(meta, df, &labels, top));
    coverage_caveats(meta, df, &unknown, &mut caveats);
    if result.buckets.is_empty() {
        return Ok(empty(base, caveats));
    }
    let expected = expected_buckets(meta)?;
    if meta.representation == "quantile" {
        return Ok(summarize_quantile(
            meta, result, base, caveats, expected, top, &cov, &labels,
        ));
    }
    let code = meta.code_node().is_some();
    let sampled = result.buckets.iter().filter(|b| b.count.is_some_and(|c| c > 0));
    let cols =
        |b: &crate::series::Bucket| -> Vec<Option<f64>> { if code { vec![b.avg] } else { vec![b.avg, b.min, b.max] } };
    let sampled: Vec<&crate::series::Bucket> = sampled.collect();
    if sampled
        .iter()
        .any(|b| cols(b).iter().any(|v| v.is_some_and(f64::is_nan)))
    {
        caveats.push("non_finite".into());
    }
    if sampled.iter().any(|b| cols(b).iter().any(Option::is_none)) {
        caveats.push("no_value".into());
    }
    if result.buckets.iter().any(|b| b.count.is_none()) && !caveats.iter().any(|c| c == "counts_unknown") {
        caveats.push("counts_unknown".into());
    }
    let kind = meta_merge_kind(meta)?;
    struct Per {
        sid: String,
        min: Option<f64>,
        max: Option<f64>,
        mean: Option<f64>,
        total: f64,
        gaps: i64,
    }
    let mut groups: Vec<(String, Vec<&crate::series::Bucket>)> = vec![];
    let mut at: HashMap<&str, usize> = HashMap::new();
    for b in &result.buckets {
        match at.get(b.series_id.as_str()) {
            Some(&i) => groups[i].1.push(b),
            None => {
                at.insert(b.series_id.as_str(), groups.len());
                groups.push((b.series_id.clone(), vec![b]));
            }
        }
    }
    let mut per: Vec<Per> = groups
        .into_iter()
        .map(|(sid, rows)| {
            let avgs: Vec<f64> = rows.iter().filter_map(|b| nan_null(b.avg)).collect();
            let plain_mean = if avgs.is_empty() {
                None
            } else {
                Some(kahan_sum(avgs.iter().copied()) / avgs.len() as f64)
            };
            let mean = match kind {
                "sample_mean" => {
                    if rows.iter().all(|b| b.count.is_some()) {
                        let total: i64 = rows
                            .iter()
                            .filter(|b| nan_null(b.avg).is_some())
                            .filter_map(|b| b.count)
                            .sum();
                        if total > 0 {
                            let s = kahan_sum(rows.iter().filter_map(|b| Some(nan_null(b.avg)? * b.count? as f64)));
                            Some(s / total as f64)
                        } else {
                            None
                        }
                    } else {
                        plain_mean
                    }
                }
                "time_mean" => plain_mean,
                _ => None,
            };
            let with_data = rows
                .iter()
                .filter(|b| b.count.is_some_and(|c| c > 0) || nan_null(b.avg).is_some())
                .count() as i64;
            Per {
                min: rows.iter().fold(None, |a, b| fmin(a, nan_null(b.min))),
                max: rows.iter().fold(None, |a, b| fmax(a, nan_null(b.max))),
                mean,
                total: kahan_sum(avgs.iter().copied()),
                gaps: (expected - with_data).max(0),
                sid,
            }
        })
        .collect();
    per.sort_by(|a, b| desc_nulls_last(a.max, b.max).then(a.sid.cmp(&b.sid)));
    let gap_sum: i64 = per.iter().map(|p| p.gaps).sum();
    if gap_sum > 0 {
        caveats.insert(0, "gaps".into());
    }
    let mut series = vec![];
    for r in per.iter().take(top) {
        let mut row = Map::new();
        row.insert("labels".into(), labels_of(&labels, &r.sid));
        row.insert("min".into(), round4(r.min));
        row.insert("max".into(), round4(r.max));
        row.insert("mean".into(), round4(r.mean));
        row.insert("gaps".into(), json!(r.gaps));
        row.insert("coverage".into(), cov.get(&r.sid).cloned().unwrap_or(Value::Null));
        if kind == "sum" {
            row.insert("total".into(), round4(Some(r.total)));
            let covered_s = ((expected - r.gaps) * meta.step_ms) as f64 / 1000.0;
            row.insert(
                "per_s".into(),
                if covered_s > 0.0 {
                    round4(Some(r.total / covered_s))
                } else {
                    Value::Null
                },
            );
        }
        series.push(Value::Object(row));
    }
    if kind == "sum" && gap_sum > 0 {
        caveats.push("total_lower_bound".into());
    }
    if kind == "ratio" || kind == "unknown" {
        base.insert("mean_unavailable".into(), json!(kind));
    }
    let mut out = base;
    out.insert("merge".into(), json!(kind));
    out.insert("series_count".into(), json!(per.len()));
    out.insert("series".into(), Value::Array(series));
    out.insert("more_series".into(), json!(per.len().saturating_sub(top)));
    out.insert("caveats".into(), json!(caveats));
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn summarize_quantile(
    meta: &DatasetMeta,
    result: &FetchResult,
    base: Map<String, Value>,
    mut caveats: Vec<String>,
    expected: i64,
    top: usize,
    cov: &HashMap<String, Value>,
    labels: &HashMap<String, Map<String, Value>>,
) -> Map<String, Value> {
    let n_min = meta.n_min.unwrap_or(0);
    struct Per {
        sid: String,
        min: Option<f64>,
        max: Option<f64>,
        n_total: i64,
        buckets: i64,
        meaningful: i64,
        gaps: i64,
    }
    let mut per: BTreeMap<&str, Per> = BTreeMap::new();
    for b in &result.buckets {
        let p = per.entry(b.series_id.as_str()).or_insert_with(|| Per {
            sid: b.series_id.clone(),
            min: None,
            max: None,
            n_total: 0,
            buckets: 0,
            meaningful: 0,
            gaps: 0,
        });
        let v = nan_null(b.avg);
        let has_value = v.is_some();
        let meaningful = has_value && b.count.is_some_and(|c| c >= n_min);
        if meaningful {
            p.min = fmin(p.min, v);
            p.max = fmax(p.max, v);
            p.meaningful += 1;
        }
        p.n_total += b.count.unwrap_or(0);
        p.buckets += i64::from(has_value);
    }
    let mut per: Vec<Per> = per.into_values().collect();
    for p in &mut per {
        p.gaps = (expected - p.buckets).max(0);
    }
    let by_n = meta.n_min.is_some();
    per.sort_by(|a, b| {
        let (x, y) = if by_n {
            (a.n_total, b.n_total)
        } else {
            (a.buckets, b.buckets)
        };
        y.cmp(&x).then(a.sid.cmp(&b.sid))
    });
    if meta.n_min.is_none() {
        caveats.push("n_unknown".into());
    } else if per.iter().any(|p| p.meaningful < p.buckets) {
        caveats.push("low_count".into());
    }
    if per.iter().map(|p| p.gaps).sum::<i64>() > 0 {
        caveats.insert(0, "gaps".into());
    }
    let series: Vec<Value> = per
        .iter()
        .take(top)
        .map(|r| {
            let mut row = Map::new();
            row.insert("labels".into(), labels_of(labels, &r.sid));
            row.insert("min".into(), round4(r.min));
            row.insert("max".into(), round4(r.max));
            row.insert("mean".into(), Value::Null);
            row.insert("n_total".into(), if by_n { json!(r.n_total) } else { Value::Null });
            row.insert("buckets".into(), json!(r.buckets));
            row.insert(
                "meaningful_buckets".into(),
                if by_n { json!(r.meaningful) } else { Value::Null },
            );
            row.insert("gaps".into(), json!(r.gaps));
            row.insert("coverage".into(), cov.get(&r.sid).cloned().unwrap_or(Value::Null));
            Value::Object(row)
        })
        .collect();
    let mut out = base;
    out.insert("series_count".into(), json!(per.len()));
    out.insert("series".into(), Value::Array(series));
    out.insert("more_series".into(), json!(per.len().saturating_sub(top)));
    out.insert("caveats".into(), json!(caveats));
    out
}

fn edge(x: f64) -> Value {
    if x.is_infinite() {
        json!(if x > 0.0 { "+Inf" } else { "-Inf" })
    } else {
        round4(Some(x))
    }
}

/// The source bucket that contains quantile q: honest bounds, never interpolated.
fn quantile_bucket_json(buckets: &[(f64, f64, f64)], q: f64) -> Value {
    match quantile_bucket(buckets, q) {
        None => Value::Null,
        Some((lo, hi)) => json!([edge(lo), edge(hi)]),
    }
}

/// `f"p{q * 100:g}"`
fn q_label(q: f64) -> String {
    format!("p{}", format_g(q * 100.0, 6))
}

/// Counts per bucket per step: n, coverage, low-n columns, and where the quantiles lie (bucket
/// bounds, only where n is enough). Never a percentile value.
pub fn summarize_distribution(
    meta: &DatasetMeta,
    dist: &DistResult,
    now_ms: i64,
    settle_ms: i64,
    top: usize,
) -> Result<Map<String, Value>> {
    let mut caveats = base_caveats(meta, now_ms, settle_ms);
    extend_unique(&mut caveats, &meta.source_caveats);
    let scheme = meta.scheme.clone().unwrap_or(json!({}));
    let linear = scheme.get("kind").and_then(Value::as_str) == Some("linear");
    let mut base = Map::new();
    base.insert("dataset".into(), json!(meta.id));
    base.insert("expr".into(), json!(meta.expr));
    base.insert("range".into(), json!([iso(meta.start_ms), iso(meta.end_ms)]));
    base.insert("step".into(), json!(format_duration(meta.step_ms)));
    base.insert("representation".into(), json!(meta.representation));
    base.insert(
        "buckets".into(),
        scheme.get("description").cloned().unwrap_or(json!("no buckets")),
    );
    base.insert("n_min".into(), json!(meta.n_min));
    let counts = if meta.code_node().is_some() {
        "as produced by the code; additive over time and adjacent buckets"
    } else if linear {
        "doc_count per step (documents per value bucket); additive over time and adjacent buckets"
    } else {
        "increase() per step; additive over time and adjacent buckets"
    };
    base.insert("counts".into(), json!(counts));
    if linear {
        base.insert(
            "bucket_resolution".into(),
            json!("the query's bucket width (re-query with a smaller interval for more detail)"),
        );
    }
    base.extend(produced_by(meta));
    if crate::pyjson::truthy(meta.series_interval.as_ref()) {
        base.insert(
            "series_interval".into(),
            meta.series_interval.clone().unwrap_or(Value::Null),
        );
    }
    if dist.columns.is_empty() {
        return Ok(empty(base, caveats));
    }
    let expected = (meta.end_ms - meta.start_ms).div_euclid(meta.step_ms) + 1;
    let n_min = meta.n_min.unwrap_or(0) as f64;
    let labels = labels_by_id(&dist.series);
    struct Per {
        sid: String,
        ns: Vec<f64>,
        columns: i64,
        zero: i64,
        low: i64,
        busiest: Option<(f64, i64)>,
        busiest_n: Option<f64>,
    }
    let mut per: BTreeMap<&str, Per> = BTreeMap::new();
    for c in &dist.columns {
        let p = per.entry(c.series_id.as_str()).or_insert_with(|| Per {
            sid: c.series_id.clone(),
            ns: vec![],
            columns: 0,
            zero: 0,
            low: 0,
            busiest: None,
            busiest_n: None,
        });
        p.ns.push(c.n);
        p.columns += 1;
        p.zero += i64::from(c.n == 0.0);
        p.low += i64::from(c.n > 0.0 && c.n < n_min);
        // the latest of the busiest columns: sort_by(n, ts).last()
        let better = match p.busiest {
            None => true,
            Some((bn, bts)) => crate::quantiles::pl_cmp(c.n, bn).then(c.ts_ms.cmp(&bts)) != Ordering::Less,
        };
        if better {
            p.busiest = Some((c.n, c.ts_ms));
        }
        p.busiest_n = fmax(p.busiest_n, Some(c.n).filter(|x| !x.is_nan()));
    }
    let mut per: Vec<(Per, f64, i64)> = per
        .into_values()
        .map(|p| {
            let n_total = kahan_sum(p.ns.iter().copied());
            let missing = (expected - p.columns).max(0);
            (p, n_total, missing)
        })
        .collect();
    per.sort_by(|a, b| crate::quantiles::pl_cmp(b.1, a.1).then(a.0.sid.cmp(&b.0.sid)));
    // merged (lo, hi) counts per series, in first-seen order
    type Merging = Vec<(f64, f64, Vec<f64>)>;
    let mut merged: HashMap<&str, Merging> = HashMap::new();
    for r in &dist.rows {
        let v = merged.entry(r.series_id.as_str()).or_default();
        match v
            .iter_mut()
            .find(|(lo, hi, _)| lo.to_bits() == r.bucket_lo.to_bits() && hi.to_bits() == r.bucket_hi.to_bits())
        {
            Some(e) => e.2.push(r.count),
            None => v.push((r.bucket_lo, r.bucket_hi, vec![r.count])),
        }
    }
    let merged: HashMap<&str, Vec<(f64, f64, f64)>> = merged
        .into_iter()
        .map(|(k, v)| (k, v.into_iter().map(|(lo, hi, c)| (lo, hi, kahan_sum(c))).collect()))
        .collect();
    if per.iter().map(|p| p.2).sum::<i64>() > 0 {
        caveats.insert(0, "gaps".into());
    }
    if per.iter().map(|p| p.0.low).sum::<i64>() > 0 {
        caveats.push("low_count".into());
    }
    if merged.values().flatten().any(|(_, hi, _)| *hi == f64::INFINITY) {
        caveats.push("overflow".into());
    }
    let mut series = vec![];
    for (p, n_total, missing) in per.iter().take(top) {
        let buckets = merged.get(p.sid.as_str()).cloned().unwrap_or_default();
        let mut qb = Map::new();
        for q in QUANTILE_BOUNDS {
            if *n_total >= min_samples(q)? as f64 {
                qb.insert(q_label(q), quantile_bucket_json(&buckets, q));
            }
        }
        let (_, bts) = p.busiest.unwrap_or((0.0, 0));
        series.push(json!({
            "labels": labels_of(&labels, &p.sid),
            "n_total": round4(Some(*n_total)),
            "columns": p.columns,
            "zero_columns": p.zero,
            "missing_columns": missing,
            "low_n_columns": p.low,
            "busiest": {"at": iso(bts), "n": round4(p.busiest_n)},
            "quantile_buckets": qb,
        }));
    }
    let mut out = base;
    out.insert("series_count".into(), json!(per.len()));
    out.insert("series".into(), Value::Array(series));
    out.insert("more_series".into(), json!(per.len().saturating_sub(top)));
    out.insert("caveats".into(), json!(caveats));
    Ok(out)
}
