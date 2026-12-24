//! Indexed view: each series as a ratio to a common baseline, log axis, 1 centred (port of
//! `charts/indexed.py`, bead 4ok.14). Polars' group sums are Kahan-compensated: reproduced.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use tn_model::ValueError;
use tn_model::series::Bucket;

fn drawn(b: &Bucket) -> bool {
    b.avg.is_some_and(f64::is_finite)
}

/// polars' grouped float sum (Kahan summation, in row order).
#[derive(Default, Clone, Copy)]
struct Kahan {
    sum: f64,
    c: f64,
}

impl Kahan {
    fn add(&mut self, x: f64) {
        let y = x - self.c;
        let t = self.sum + y;
        self.c = (t - self.sum) - y;
        self.sum = t;
    }
}

/// Count-weighted mean of bucket means = the mean of every sample in the window (mergeable);
/// None for a series whose counts sum to 0.
pub fn window_baselines(buckets: &[Bucket]) -> BTreeMap<String, Option<f64>> {
    let mut acc: HashMap<&str, (Kahan, i64)> = HashMap::new();
    for b in buckets.iter().filter(|b| drawn(b)) {
        let count = b.count.unwrap_or(0);
        let e = acc.entry(&b.series_id).or_default();
        e.0.add(b.avg.unwrap_or_default() * count as f64);
        e.1 += count;
    }
    acc.into_iter()
        .map(|(s, (k, n))| (s.to_string(), (n > 0).then(|| k.sum / n as f64)))
        .collect()
}

/// Reference buckets moved onto the panel's time grid.
pub fn shifted(reference: &[Bucket], shift_ms: i64) -> Vec<Bucket> {
    reference
        .iter()
        .map(|b| Bucket {
            ts_ms: b.ts_ms + shift_ms,
            ..b.clone()
        })
        .collect()
}

/// Warnings of an indexed view (series not indexed, steps not drawn); `Err` when nothing can be
/// indexed or the baseline cannot be had. `names`: display names by series id.
pub fn check_index(
    baseline: &str,
    representation: &str,
    n_min: Option<i64>,
    cur: &[Bucket],
    ref_on_grid: Option<&[Bucket]>,
    names: &HashMap<String, String>,
) -> Result<Vec<String>, ValueError> {
    let quantile = representation == "quantile";
    let ids: Vec<&str> = cur
        .iter()
        .map(|b| b.series_id.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut hidden = 0usize;
    let bad: Vec<&str> = if baseline == "window" {
        if quantile {
            return Err(ValueError::new(
                "a percentile series cannot be indexed to its mean over the time range: that would average percentiles; use baseline=previous or week (pointwise, n-gated)",
            ));
        }
        let b = window_baselines(cur);
        ids.iter()
            .copied()
            .filter(|s| b.get(*s).copied().flatten().unwrap_or(0.0) <= 0.0)
            .collect()
    } else {
        let Some(reference) = ref_on_grid else {
            return Err(ValueError::new(format!(
                "no {baseline} reference fetched for this panel yet"
            )));
        };
        // left join of the drawn current cells on the drawn reference cells
        let mut by_key: HashMap<(&str, i64), Vec<&Bucket>> = HashMap::new();
        for r in reference.iter().filter(|b| drawn(b)) {
            by_key.entry((&r.series_id, r.ts_ms)).or_default().push(r);
        }
        let ok_of = |r: Option<&Bucket>| -> bool {
            let base = r.and_then(|r| r.avg).unwrap_or(0.0);
            let mut ok = base > 0.0;
            if quantile && let Some(n) = n_min {
                ok = ok && r.and_then(|r| r.count).unwrap_or(0) >= n;
            }
            ok
        };
        let mut joined: Vec<(&str, bool)> = vec![];
        for c in cur.iter().filter(|b| drawn(b)) {
            match by_key.get(&(c.series_id.as_str(), c.ts_ms)) {
                Some(rs) => {
                    joined.extend(rs.iter().map(|r| (c.series_id.as_str(), ok_of(Some(r)))))
                }
                None => joined.push((c.series_id.as_str(), ok_of(None))),
            }
        }
        let mut per: HashMap<&str, usize> = HashMap::new();
        for (s, ok) in &joined {
            *per.entry(s).or_default() += *ok as usize;
        }
        let bad: Vec<&str> = ids
            .iter()
            .copied()
            .filter(|s| per.get(s).copied().unwrap_or(0) == 0)
            .collect();
        let bad_set: HashSet<&str> = bad.iter().copied().collect();
        hidden = joined
            .iter()
            .filter(|(s, ok)| !bad_set.contains(s) && !ok)
            .count();
        bad
    };
    if bad.len() == ids.len() {
        return Err(ValueError::new(
            "no series has a baseline > 0 (missing, zero or negative): nothing to index",
        ));
    }
    let mut out = vec![];
    if !bad.is_empty() {
        let shown: Vec<&str> = bad
            .iter()
            .map(|s| names.get(*s).map_or(*s, String::as_str))
            .collect();
        out.push(format!(
            "not indexed (baseline missing or ≤ 0): {}",
            shown.join(", ")
        ));
    }
    if hidden > 0 {
        out.push(format!(
            "{hidden} step(s) without a usable baseline are not drawn"
        ));
    }
    Ok(out)
}
