//! Where a quantile lies in a histogram: the SOURCE bucket holding it (port of
//! `analysis/quantiles.py`, spec §5.1). Never interpolated, and only where the column holds
//! enough observations (n >= min_samples(q)).

use std::cmp::Ordering;
use std::collections::HashMap;

use crate::distribution::{ColumnRow, DistRow};
use crate::error::Result;
use crate::exprkind::min_samples;
use crate::pyjson::format_g;
use crate::pytext::{kahan_sum, py_sum};

const EPS: f64 = 1e-12;

/// JSON key for q; equals JS String(q) for QUANTILE_CHOICES ("0.5", "0.999").
pub fn q_key(q: f64) -> String {
    format_g(q, 6)
}

/// polars' float ordering: NaN sorts after every number.
pub(crate) fn pl_cmp(a: f64, b: f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        _ => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
    }
}

/// The (lo, hi) of the bucket holding quantile q of (lo, hi, count) buckets.
pub fn quantile_bucket(buckets: &[(f64, f64, f64)], q: f64) -> Option<(f64, f64)> {
    let mut ordered = buckets.to_vec();
    // Python sorts tuples (hi, lo): NaN compares false both ways, which this treats as equal
    ordered.sort_by(|a, b| {
        a.1.partial_cmp(&b.1)
            .unwrap_or(Ordering::Equal)
            .then(a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal))
    });
    let total = py_sum(ordered.iter().map(|b| b.2));
    if total.partial_cmp(&0.0) != Some(Ordering::Greater) {
        return None;
    }
    let mut acc = 0.0;
    for (lo, hi, c) in ordered {
        acc += c;
        if acc >= q * total * (1.0 - EPS) {
            return Some((lo, hi));
        }
    }
    None
}

/// One series' track of the bucket holding q, per column.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuantileTrack {
    pub ts: Vec<i64>,
    pub lo: Vec<f64>,
    pub hi: Vec<f64>,
}

/// `{series_id: {q_key: track}}`, both levels in Python's dict order.
pub type ColumnQuantiles = Vec<(String, Vec<(String, QuantileTrack)>)>;

/// {series_id: {q_key: track}} in Python's dict order: per column, the bucket holding q,
/// n-gated. Errors for a q outside (0, 1).
pub fn column_quantiles(
    rows: &[DistRow],
    cols: &[ColumnRow],
    qs: &[f64],
) -> Result<ColumnQuantiles> {
    let mut walk: Vec<&DistRow> = rows.iter().filter(|r| r.count > 0.0).collect();
    walk.sort_by(|a, b| {
        a.series_id
            .cmp(&b.series_id)
            .then(a.ts_ms.cmp(&b.ts_ms))
            .then(pl_cmp(a.bucket_hi, b.bucket_hi))
            .then(pl_cmp(a.bucket_lo, b.bucket_lo))
    });
    let mut n_of: HashMap<(&str, i64), f64> = HashMap::new();
    for c in cols {
        n_of.entry((c.series_id.as_str(), c.ts_ms)).or_insert(c.n);
    }
    // per group: acc (cumulative) and total (Kahan), then the inner join on cols
    struct W<'a> {
        r: &'a DistRow,
        acc: f64,
        total: f64,
        n: f64,
    }
    let mut joined: Vec<W> = vec![];
    let mut i = 0;
    while i < walk.len() {
        let mut j = i;
        while j < walk.len()
            && walk[j].series_id == walk[i].series_id
            && walk[j].ts_ms == walk[i].ts_ms
        {
            j += 1;
        }
        let total = kahan_sum(walk[i..j].iter().map(|r| r.count));
        let mut acc = 0.0;
        for r in &walk[i..j] {
            acc += r.count;
            if let Some(n) = n_of.get(&(r.series_id.as_str(), r.ts_ms)) {
                joined.push(W {
                    r,
                    acc,
                    total,
                    n: *n,
                });
            }
        }
        i = j;
    }
    let mut out: ColumnQuantiles = vec![];
    for &q in qs {
        let need = min_samples(q)? as f64;
        let mut last: Option<(&str, i64)> = None;
        let mut fresh: Vec<String> = vec![];
        for w in &joined {
            let key = (w.r.series_id.as_str(), w.r.ts_ms);
            if last == Some(key) || !(w.n >= need && w.acc >= q * w.total * (1.0 - EPS)) {
                continue;
            }
            last = Some(key);
            let at = match out.iter().position(|(s, _)| s == key.0) {
                Some(p) => p,
                None => {
                    out.push((key.0.to_string(), vec![]));
                    out.len() - 1
                }
            };
            let tracks = &mut out[at].1;
            let k = q_key(q);
            let t = match tracks.iter().position(|(qk, _)| *qk == k) {
                Some(p) => p,
                None => {
                    tracks.push((k, QuantileTrack::default()));
                    tracks.len() - 1
                }
            };
            if !fresh.iter().any(|x| x == key.0) {
                fresh.push(key.0.to_string());
                tracks[t].1 = QuantileTrack::default(); // a repeated q replaces its entry
            }
            let tr = &mut tracks[t].1;
            tr.ts.push(w.r.ts_ms);
            tr.lo.push(w.r.bucket_lo);
            tr.hi.push(w.r.bucket_hi);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_holding_q() {
        let b = [(0.0, 1.0, 5.0), (1.0, 2.0, 5.0)];
        assert_eq!(quantile_bucket(&b, 0.5), Some((0.0, 1.0)));
        assert_eq!(quantile_bucket(&b, 0.9), Some((1.0, 2.0)));
        assert_eq!(quantile_bucket(&[], 0.5), None);
        assert_eq!(q_key(0.999), "0.999");
    }
}
