//! Histogram query results -> per-step distribution rows (port of `analysis/histogram.py`,
//! spec §3.2, §4.1). Counts come from increase() over a window equal to the step, so columns
//! tile time and are additive. Quantiles are never an input here.

use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::distribution::{BucketScheme, ColumnRow, DistResult, DistRow, VM_PER_DECADE};
use crate::error::{Result, ValueError};
use crate::pyjson::{py_repr, repr_str};
use crate::pytext::{py_float, strip};
use crate::series::{Labels, SeriesRow, labels_json, series_id};
use crate::time::{format_duration, round_half_even};

pub const GROUPING: [&str; 2] = ["le", "vmrange"];
const TOL: f64 = 1e-9;
/// The hint Python's `SourceError` carries for two series that differ only by `__name__`.
pub const NAME_CLASH_HINT: &str =
    "select one metric name, or aggregate them apart, e.g. sum by (le, ...) (...)";

/// (series id, step ts) and its (le, cumulative count) pairs
type ClassicCell = ((String, i64), Vec<(f64, Option<f64>)>);

/// (lo, hi, count)
pub type HBucket = (f64, f64, f64);

// Python `$` also matches before a trailing newline
static LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z_][a-zA-Z0-9_]*\n?$").expect("regex"));

/// One expression for all forms: classic keeps `le`, VictoriaMetrics keeps `vmrange`, native
/// histograms have neither and come back in a `histograms` field.
pub fn histogram_expr(selector: &str, by: &[String], step_ms: i64) -> Result<String> {
    for label in by {
        if !LABEL.is_match(label) || GROUPING.contains(&label.as_str()) {
            return Err(ValueError::new(format!(
                "invalid group-by label {}",
                repr_str(label)
            )));
        }
    }
    let mut labels: Vec<&str> = GROUPING.to_vec();
    labels.extend(by.iter().map(String::as_str));
    Ok(format!(
        "sum by ({}) (increase({}[{}]))",
        labels.join(", "),
        strip(selector),
        format_duration(step_ms)
    ))
}

/// One series at one step: (le, cumulative count) pairs -> non-zero buckets, n, problems
/// (`missing_inf`, `non_monotonic`). Pairs with an equal `le` are one dict key in Python: pass
/// them deduplicated. None when no finite count is present.
pub fn cumulative_to_buckets(
    cum: &[(f64, Option<f64>)],
) -> Option<(Vec<HBucket>, f64, BTreeSet<String>)> {
    let mut points: Vec<(f64, f64)> = cum
        .iter()
        .filter_map(|(le, v)| v.filter(|x| x.is_finite()).map(|x| (*le, x)))
        .collect();
    if points.is_empty() {
        return None;
    }
    points.sort_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.1.total_cmp(&b.1))
    });
    let mut problems = BTreeSet::new();
    if points[points.len() - 1].0 != f64::INFINITY {
        problems.insert("missing_inf".to_string());
    }
    let mut out = vec![];
    let (mut prev_le, mut prev_c) = (f64::NEG_INFINITY, 0.0f64);
    for (le, mut c) in points {
        if c < prev_c {
            if prev_c - c > TOL * 1f64.max(prev_c) {
                problems.insert("non_monotonic".to_string());
            }
            c = prev_c;
        }
        if c > prev_c {
            out.push((prev_le, le, c - prev_c));
        }
        (prev_le, prev_c) = (le, c);
    }
    Some((out, prev_c, problems))
}

fn float_of(v: &Value) -> Result<f64> {
    match v {
        Value::Number(n) => Ok(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => py_float(s).ok_or_else(|| {
            ValueError::new(format!(
                "could not convert string to float: {}",
                repr_str(s)
            ))
        }),
        Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
        other => Err(ValueError::new(format!(
            "float() argument must be a string or a real number, not {}",
            py_type(other)
        ))),
    }
}

fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "'NoneType'",
        Value::Bool(_) => "'bool'",
        Value::Number(_) => "'float'",
        Value::String(_) => "'str'",
        Value::Array(_) => "'list'",
        Value::Object(_) => "'dict'",
    }
}

/// One native histogram sample {count, sum, buckets: [[rule, lo, hi, count], ...]}: (non-zero
/// buckets, the histogram's own count).
pub fn native_buckets(h: &Value) -> Result<(Vec<HBucket>, f64)> {
    let n = float_of(
        h.get("count")
            .ok_or_else(|| ValueError::new("KeyError: 'count'"))?,
    )?;
    let mut out = vec![];
    if let Some(bs) = h.get("buckets").and_then(Value::as_array) {
        for b in bs {
            let b = b
                .as_array()
                .filter(|a| a.len() == 4)
                .ok_or_else(|| ValueError::new("malformed native bucket"))?;
            let c = float_of(&b[3])?;
            if c.is_finite() && c > 0.0 {
                out.push((float_of(&b[1])?, float_of(&b[2])?, c));
            }
        }
    }
    Ok((out, n))
}

/// Coarsest exponential schema with every bucket on its grid; None for custom bounds.
pub fn native_schema(pairs: &[(f64, f64)]) -> Option<i64> {
    let mut best: Option<i64> = None;
    for &(lo, hi) in pairs {
        if !(lo.is_finite() && hi.is_finite()) {
            return None;
        }
        let (a, b) = if lo.abs() <= hi.abs() {
            (lo.abs(), hi.abs())
        } else {
            (hi.abs(), lo.abs())
        };
        if a == 0.0 || a == b {
            continue;
        }
        let s = -(b / a).log2().log2();
        let rs = round_half_even(s);
        if (s - rs).abs() > 1e-6 {
            return None;
        }
        let idx = b.log2() * 2f64.powi(rs as i32);
        if (idx - round_half_even(idx)).abs() > 1e-6 {
            return None;
        }
        let r = rs as i64;
        best = Some(best.map_or(r, |x| x.min(r)));
    }
    best
}

/// VictoriaMetrics bucket label "lo...hi".
pub fn parse_vmrange(text: &str) -> Result<(f64, f64)> {
    let malformed = || ValueError::new(format!("malformed vmrange {}", repr_str(text)));
    let Some((lo, hi)) = text.split_once("...") else {
        return Err(malformed());
    };
    let conv = |s: &str| {
        py_float(s).ok_or_else(|| {
            ValueError::new(format!(
                "could not convert string to float: {}",
                repr_str(s)
            ))
        })
    };
    let (a, b) = (conv(lo)?, conv(hi)?);
    if a.partial_cmp(&b)
        .is_none_or(|o| o == std::cmp::Ordering::Greater)
    {
        return Err(malformed());
    }
    Ok((a, b))
}

fn ts_of(v: &Value) -> Result<i64> {
    Ok(round_half_even(float_of(v)? * 1000.0) as i64)
}

fn fractional(x: f64) -> bool {
    (x - round_half_even(x)).abs() > 1e-6
}

/// Is `e` the error Python raises as `SourceError` (two series differ only by `__name__`)?
pub fn is_name_clash(e: &ValueError) -> bool {
    e.0.starts_with("series ") && e.0.contains("differ only by __name__")
}

fn sample_pair(s: &Value) -> Result<(&Value, &Value)> {
    match s.as_array() {
        Some(a) if a.len() == 2 => Ok((&a[0], &a[1])),
        _ => Err(ValueError::new(format!("malformed sample {}", py_repr(s)))),
    }
}

/// Parse a query_range matrix of `histogram_expr(...)`. Errors when the result is malformed or
/// not a histogram (Python's ValueError text; the `__name__` clash, a `SourceError` in Python,
/// keeps its message and is told apart by `is_name_clash`, its hint is `NAME_CLASH_HINT`).
pub fn from_matrix(source: &str, result: &[Value], expr: &str) -> Result<DistResult> {
    let mut labels_by_sid: HashMap<String, Labels> = HashMap::new();
    // (sid, t) -> [(le, value)] in insertion order (a dict keyed by float le)
    let mut classic: Vec<ClassicCell> = vec![];
    let mut classic_at: HashMap<(String, i64), usize> = HashMap::new();
    let mut les_by_sid: HashMap<String, Vec<f64>> = HashMap::new();
    let mut cols: HashMap<(String, i64), f64> = HashMap::new();
    let mut rows: Vec<(i64, String, f64, f64, f64)> = vec![];
    let mut forms: BTreeSet<&str> = BTreeSet::new();
    let mut pairs: Vec<(f64, f64)> = vec![];
    let mut named: HashMap<(String, Option<String>, Option<String>), Option<String>> =
        HashMap::new();
    for item in result {
        let Some(metric) = item.get("metric").and_then(Value::as_object) else {
            return Err(ValueError::new(format!(
                "malformed series {} in query result",
                py_repr(item)
            )));
        };
        let (mut name, mut le, mut vmrange) = (None, None, None);
        let mut labels = Labels::new();
        let mut shown: Vec<(String, String)> = vec![];
        for (k, v) in metric {
            let v = match v {
                Value::String(s) => s.clone(),
                other => crate::pyjson::py_str(other),
            };
            match k.as_str() {
                "__name__" => name = Some(v),
                "le" => le = Some(v),
                "vmrange" => vmrange = Some(v),
                _ => {
                    labels.insert(k.clone(), v.clone());
                    shown.push((k.clone(), v));
                }
            }
        }
        let sid = series_id(source, &labels);
        let key = (sid.clone(), le.clone(), vmrange.clone());
        if let Some(prev) = named.get(&key)
            && *prev != name
        {
            let r = |n: &Option<String>| n.as_deref().map_or("None".to_string(), repr_str);
            let shared: Vec<String> = shown
                .iter()
                .map(|(k, v)| format!("{}: {}", repr_str(k), repr_str(v)))
                .collect();
            return Err(ValueError::new(format!(
                "series {} and {} differ only by __name__ (shared labels {{{}}}): they cannot be told apart in one dataset",
                r(prev),
                r(&name),
                shared.join(", ")
            )));
        }
        named.insert(key, name);
        labels_by_sid.insert(sid.clone(), labels);
        let values = item
            .get("values")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty());
        if item.get("histograms").is_some() && values.is_some() {
            return Err(ValueError::new(
                "a series mixes float and native histogram samples (migration?); narrow the selector or time range",
            ));
        }
        if let Some(hs) = item.get("histograms").and_then(Value::as_array) {
            for sample in hs {
                forms.insert("native");
                let (t, h) = sample_pair(sample)?;
                let t = ts_of(t)?;
                let (buckets, n) = native_buckets(h)?;
                if !n.is_finite() {
                    continue;
                }
                cols.insert((sid.clone(), t), n);
                for (lo, hi, c) in buckets {
                    rows.push((t, sid.clone(), lo, hi, c));
                    if !pairs.iter().any(|p| p.0 == lo && p.1 == hi) {
                        pairs.push((lo, hi));
                    }
                }
            }
        }
        for sample in values.into_iter().flatten() {
            let (t, x) = sample_pair(sample)?;
            let (t, x) = (ts_of(t)?, float_of(x)?);
            if let Some(le) = &le {
                forms.insert("classic");
                let edge = py_float(le).ok_or_else(|| {
                    ValueError::new(format!(
                        "could not convert string to float: {}",
                        repr_str(le)
                    ))
                })?;
                let set = les_by_sid.entry(sid.clone()).or_default();
                if !set.contains(&edge) {
                    set.push(edge);
                }
                let k = (sid.clone(), t);
                let idx = *classic_at.entry(k.clone()).or_insert_with(|| {
                    classic.push((k, vec![]));
                    classic.len() - 1
                });
                let cum = &mut classic[idx].1;
                match cum.iter_mut().find(|(e, _)| *e == edge) {
                    Some(slot) => slot.1 = Some(x),
                    None => cum.push((edge, Some(x))),
                }
            } else if let Some(vr) = &vmrange {
                forms.insert("vmrange");
                let (lo, hi) = parse_vmrange(vr)?;
                if !x.is_finite() {
                    continue;
                }
                *cols.entry((sid.clone(), t)).or_insert(0.0) += x;
                if x > 0.0 {
                    rows.push((t, sid.clone(), lo, hi, x));
                }
            } else {
                return Err(ValueError::new(
                    "not a histogram: a series has neither an le nor a vmrange label",
                ));
            }
        }
    }
    let mut caveats: BTreeSet<String> = BTreeSet::new();
    for ((sid, t), cum) in &classic {
        let Some((buckets, n, problems)) = cumulative_to_buckets(cum) else {
            continue;
        };
        caveats.extend(problems);
        cols.insert((sid.clone(), *t), n);
        rows.extend(
            buckets
                .into_iter()
                .map(|(lo, hi, c)| (*t, sid.clone(), lo, hi, c)),
        );
    }
    if forms.len() > 1 {
        return Err(ValueError::new(format!(
            "selector matched several histogram forms: {}",
            forms.iter().copied().collect::<Vec<_>>().join(", ")
        )));
    }
    if cols.values().any(|n| fractional(*n)) || rows.iter().any(|r| fractional(r.4)) {
        caveats.insert("estimated_counts".into());
    }
    let scheme = scheme(&forms, &les_by_sid, &pairs);
    Ok(tables(rows, cols, labels_by_sid, scheme, expr, caveats))
}

fn sorted_floats(mut v: Vec<f64>) -> Vec<f64> {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    v
}

fn scheme(
    forms: &BTreeSet<&str>,
    les_by_sid: &HashMap<String, Vec<f64>>,
    pairs: &[(f64, f64)],
) -> BucketScheme {
    let Some(form) = forms.iter().next() else {
        return BucketScheme::none();
    };
    match *form {
        "classic" => {
            let mut sets = les_by_sid.values();
            let common: Vec<f64> = match sets.next() {
                Some(first) => {
                    let rest: Vec<&Vec<f64>> = sets.collect();
                    first
                        .iter()
                        .copied()
                        .filter(|e| rest.iter().all(|s| s.contains(e)))
                        .collect()
                }
                None => vec![],
            };
            let mut s = BucketScheme::of("classic");
            s.edges = sorted_floats(common.into_iter().filter(|e| e.is_finite()).collect());
            s
        }
        "native" => {
            if let Some(schema) = native_schema(pairs) {
                let mut s = BucketScheme::of("native");
                s.schema = Some(schema);
                return s;
            }
            let mut edges: Vec<f64> = vec![];
            for &(lo, hi) in pairs {
                for e in [lo, hi] {
                    if e.is_finite() && !edges.contains(&e) {
                        edges.push(e);
                    }
                }
            }
            let mut s = BucketScheme::of("custom");
            s.edges = sorted_floats(edges);
            s
        }
        _ => {
            let mut s = BucketScheme::of("vmrange");
            s.per_decade = Some(VM_PER_DECADE);
            s
        }
    }
}

fn tables(
    mut rows: Vec<(i64, String, f64, f64, f64)>,
    cols: HashMap<(String, i64), f64>,
    labels_by_sid: HashMap<String, Labels>,
    scheme: BucketScheme,
    expr: &str,
    caveats: BTreeSet<String>,
) -> DistResult {
    rows.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then(a.0.cmp(&b.0))
            .then(a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal))
    });
    let mut keys: Vec<(String, i64)> = cols.keys().cloned().collect();
    keys.sort();
    let mut sids: Vec<&String> = labels_by_sid.keys().collect();
    sids.sort();
    DistResult {
        rows: rows
            .into_iter()
            .map(|(ts_ms, series_id, bucket_lo, bucket_hi, count)| DistRow {
                ts_ms,
                series_id,
                bucket_lo,
                bucket_hi,
                count,
            })
            .collect(),
        columns: keys
            .iter()
            .map(|k| ColumnRow {
                ts_ms: k.1,
                series_id: k.0.clone(),
                n: cols[k],
            })
            .collect(),
        series: sids
            .into_iter()
            .map(|s| SeriesRow {
                series_id: s.clone(),
                labels: labels_json(&labels_by_sid[s]),
            })
            .collect(),
        scheme,
        expr: expr.to_string(),
        caveats: caveats.into_iter().collect(),
        failed: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unit_cases() {
        assert_eq!(
            histogram_expr(r#"lat_bucket{job="a"}"#, &["region".into()], 60_000).unwrap(),
            r#"sum by (le, vmrange, region) (increase(lat_bucket{job="a"}[1m]))"#
        );
        for l in ["le", "vmrange", "a-b", ""] {
            assert!(histogram_expr("x_bucket", &[l.into()], 60_000).is_err());
        }
        let (b, n, p) = cumulative_to_buckets(&[
            (0.1, Some(5.0)),
            (1.0, Some(4.0)),
            (f64::INFINITY, Some(6.0)),
        ])
        .unwrap();
        assert_eq!(p.into_iter().collect::<Vec<_>>(), vec!["non_monotonic"]);
        assert_eq!(
            b,
            vec![(f64::NEG_INFINITY, 0.1, 5.0), (1.0, f64::INFINITY, 1.0)]
        );
        assert_eq!(n, 6.0);
        let r = from_matrix(
            "s",
            &[json!({"metric": {"le": "1"}, "values": [[1, "2"]]})],
            "e",
        )
        .unwrap();
        assert_eq!(r.caveats, vec!["missing_inf"]);
        assert_eq!(native_schema(&[(1.0, 2.0), (2.0, 4.0)]), Some(0));
        assert!(parse_vmrange("1...0").is_err());
    }
}
