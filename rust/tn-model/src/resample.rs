//! Re-aggregation that never erodes peaks or biases means (port of `analysis/resample.py`).

use std::collections::HashMap;

use crate::error::{Result, ValueError};
use crate::mergekind::unmergeable;
use crate::pytext::{floordiv, kahan_mean, kahan_sum};
use crate::series::Bucket;
use crate::time::{TimeRange, format_duration};

/// Merge buckets into coarser ones ending at multiples of new_step_ms, by the rule of `kind`
/// (the dataset's `merge_kind`). Errors for kinds that cannot be merged.
pub fn rebucket(buckets: &[Bucket], new_step_ms: i64, kind: &str) -> Result<Vec<Bucket>> {
    if unmergeable(kind) {
        return Err(ValueError::new(format!(
            "{kind} buckets cannot be merged: keep the dataset's own step"
        )));
    }
    if buckets.is_empty() {
        return Ok(vec![]);
    }
    if !matches!(kind, "sample_mean" | "time_mean" | "sum" | "max" | "min") {
        return Err(ValueError::new(format!(
            "KeyError: {}",
            crate::pyjson::repr_str(kind)
        )));
    }
    let k = new_step_ms;
    let mut at: HashMap<(&str, i64), usize> = HashMap::new();
    let mut groups: Vec<(&str, i64, Vec<&Bucket>)> = vec![];
    for b in buckets {
        let key = (b.series_id.as_str(), floordiv(b.ts_ms + k - 1, k) * k);
        match at.get(&key) {
            Some(&i) => groups[i].2.push(b),
            None => {
                at.insert(key, groups.len());
                groups.push((key.0, key.1, vec![b]));
            }
        }
    }
    let nonan = |v: Option<f64>| v.filter(|x| !x.is_nan()); // fill_nan(None)
    let mut out: Vec<Bucket> = groups
        .into_iter()
        .map(|(sid, ts, g)| {
            let nan_in = g.iter().any(|b| {
                [b.avg, b.min, b.max]
                    .iter()
                    .any(|v| v.is_some_and(f64::is_nan))
            });
            let avgs: Vec<f64> = g.iter().filter_map(|b| nonan(b.avg)).collect();
            let has_value = !avgs.is_empty();
            let known = g.iter().all(|b| b.count.is_some());
            let total: i64 = g.iter().filter_map(|b| b.count).sum();
            let weight: i64 = g
                .iter()
                .filter(|b| nonan(b.avg).is_some())
                .filter_map(|b| b.count)
                .sum();
            let column = |pick: fn(&Bucket) -> Option<f64>| -> Vec<f64> {
                g.iter().filter_map(|b| nonan(pick(b))).collect()
            };
            let max_of = |xs: Vec<f64>| xs.into_iter().reduce(f64::max);
            let min_of = |xs: Vec<f64>| xs.into_iter().reduce(f64::min);
            // the first branch whose condition holds gives the value (which may be null)
            let first: Option<Option<f64>> = match kind {
                "sample_mean" => {
                    if !known {
                        Some(kahan_mean(&avgs))
                    } else if weight > 0 {
                        let products = g
                            .iter()
                            .filter_map(|b| Some(nonan(b.avg)? * b.count? as f64));
                        Some(Some(kahan_sum(products) / weight as f64))
                    } else {
                        None
                    }
                }
                "time_mean" | "sum" => has_value.then(|| kahan_mean(&avgs)),
                "max" => has_value.then(|| max_of(column(|b| b.max))),
                _ => has_value.then(|| min_of(column(|b| b.min))),
            };
            let avg = match first {
                Some(v) => v,
                None if nan_in => Some(f64::NAN),
                None => None,
            };
            let envelope = |pick: fn(&Bucket) -> Option<f64>,
                            agg: fn(Vec<f64>) -> Option<f64>|
             -> Option<f64> {
                if g.iter()
                    .any(|b| nonan(pick(b)).is_none() && nonan(b.avg).is_some())
                {
                    None
                } else if g.iter().all(|b| nonan(pick(b)).is_none()) && nan_in {
                    Some(f64::NAN)
                } else {
                    agg(g.iter().filter_map(|b| nonan(pick(b))).collect())
                }
            };
            Bucket {
                ts_ms: ts,
                series_id: sid.to_string(),
                avg,
                min: envelope(|b| b.min, |xs| xs.into_iter().reduce(f64::min)),
                max: envelope(|b| b.max, |xs| xs.into_iter().reduce(f64::max)),
                count: known.then_some(total),
            }
        })
        .collect();
    out.sort_by(|a, b| a.series_id.cmp(&b.series_id).then(a.ts_ms.cmp(&b.ts_ms)));
    Ok(out)
}

/// The query step times the smallest factor that fits the time range in `width_px` buckets.
pub fn coarse_step(step_ms: i64, rng: &TimeRange, width_px: i64) -> i64 {
    let n_buckets = floordiv(rng.end_ms - rng.start_ms, step_ms) + 1;
    step_ms * 1i64.max((n_buckets as f64 / width_px.max(1) as f64).ceil() as i64)
}

/// Reduce to roughly one bucket per pixel by the rule of `kind`; unmergeable kinds stay at
/// their own step.
pub fn lod(
    buckets: &[Bucket],
    step_ms: i64,
    rng: &TimeRange,
    width_px: i64,
    kind: &str,
) -> Result<(Vec<Bucket>, i64)> {
    let new_step = coarse_step(step_ms, rng, width_px);
    if unmergeable(kind) || new_step == step_ms {
        return Ok((buckets.to_vec(), step_ms));
    }
    Ok((rebucket(buckets, new_step, kind)?, new_step))
}

/// principle 19's applicability condition for merging query buckets over time (09qv.2)
pub const MERGEABLE_OVER_TIME: &str = "mergeable_over_time";

fn rule(kind: &str) -> &'static str {
    match kind {
        "sample_mean" => "the count-weighted mean of the bucket averages",
        "time_mean" => "the time-weighted mean (equal weight per query bucket)",
        "sum" => "the per-tile mean (their total is the sum)",
        "max" => "the maximum",
        _ => "the minimum",
    }
}

fn why(kind: &str) -> &'static str {
    match kind {
        "ratio" => "a ratio merges as the ratio of its parts' sums, never the mean of ratios",
        "quantile" => "percentiles are never merged",
        _ => "no merge rule is known for this expression",
    }
}

/// `{condition, required, observed, met}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Condition {
    pub condition: String,
    pub required: String,
    pub observed: String,
    pub met: bool,
}

/// Python's `NotApplicable(ValueError)`: the message and the failed condition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotApplicable {
    pub message: String,
    pub condition: Condition,
}

impl std::fmt::Display for NotApplicable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for NotApplicable {}

impl From<NotApplicable> for ValueError {
    fn from(e: NotApplicable) -> ValueError {
        ValueError(e.message)
    }
}

/// The condition for merging query buckets of `kind` over time, checked.
pub fn mergeable_over_time(kind: &str, counts_known: bool) -> Condition {
    let met = !unmergeable(kind);
    let observed = if !met {
        format!("{kind}: {}", why(kind))
    } else if kind == "sample_mean" && !counts_known {
        "sample_mean with unknown counts: merged as a time mean (equal weight)".to_string()
    } else {
        format!("{kind}: merged as {}", rule(kind))
    };
    Condition {
        condition: MERGEABLE_OVER_TIME.into(),
        required: "a merge kind with a rule over time (sample_mean, time_mean, sum, max, min)"
            .into(),
        observed,
        met,
    }
}

/// The `mergeable_over_time` condition of an op that coarsens a time range of more than `cap`
/// query steps; NotApplicable when `kind` cannot be merged.
pub fn require_mergeable(
    op: &str,
    kind: &str,
    step_ms: i64,
    rng: &TimeRange,
    cap: i64,
    counts_known: bool,
) -> std::result::Result<Condition, NotApplicable> {
    let cond = mergeable_over_time(kind, counts_known);
    if !cond.met {
        return Err(not_mergeable(op, &cond, step_ms, rng, cap));
    }
    Ok(cond)
}

/// The refusal of an op whose time range needs coarsening and whose `cond` failed.
pub fn not_mergeable(
    op: &str,
    cond: &Condition,
    step_ms: i64,
    rng: &TimeRange,
    cap: i64,
) -> NotApplicable {
    let n = floordiv(rng.end_ms - rng.start_ms, step_ms) + 1;
    let coarse = format_duration(coarse_step(step_ms, rng, cap));
    NotApplicable {
        message: format!(
            "{op} not applicable: condition {} failed (required: {}; observed: {}). {n} query steps exceed {op}'s \
{cap} and the query buckets cannot be merged locally (hint: a shorter time range of \
<= {cap} query steps, or re-query at a query step >= {coarse} so the source \
evaluates the expression per bucket)",
            cond.condition, cond.required, cond.observed
        ),
        condition: cond.clone(),
    }
}

/// A ratio's numerator and denominator merged into coarser buckets ending at multiples of
/// new_step_ms (each part's mean over the merged query buckets): (ts, numerator, denominator).
pub fn merge_ratio_parts(
    ts: &[i64],
    num: &[f64],
    den: &[f64],
    new_step_ms: i64,
) -> (Vec<i64>, Vec<f64>, Vec<f64>) {
    let k = new_step_ms;
    let end: Vec<i64> = ts.iter().map(|t| floordiv(t + k - 1, k) * k).collect();
    let mut out_ts = end.clone();
    out_ts.sort_unstable();
    out_ts.dedup();
    let mut sums = [vec![0.0; out_ts.len()], vec![0.0; out_ts.len()]];
    let mut n = vec![0i64; out_ts.len()];
    for (i, e) in end.iter().enumerate() {
        let j = out_ts.binary_search(e).expect("present");
        sums[0][j] += num[i];
        sums[1][j] += den[i];
        n[j] += 1;
    }
    let [a, b] = sums;
    let mean = |v: Vec<f64>| {
        v.into_iter()
            .zip(&n)
            .map(|(s, c)| s / *c as f64)
            .collect::<Vec<f64>>()
    };
    (out_ts, mean(a), mean(b))
}
