//! Requests in flight derived from access-log documents (port of `sources/inflight.py`; pure,
//! no I/O).
//!
//! Each document is one request spanning [start, start + duration) (`timestamp: start`) or
//! [end − duration, end) (`timestamp: end`), and the number in flight at time u is the number
//! of spans holding u. Per query bucket [t − step, t) the adapter reports the exact time average
//! of that count (avg) and its min and max inside the bucket, from every document.
//!
//! The time average uses the integral F(t) = ∫ L = Σ_{s<t} (t − s) − Σ_{e<t} (t − e) over sorted
//! starts s and ends e (prefix sums), so a bucket's average is (F(t) − F(t − step)) / step. The
//! arithmetic follows numpy's (sequential cumsum, searchsorted) so the values are bit-equal.

use std::cmp::Ordering;

use crate::esquery::Anchor;

/// documents read at most for one in_flight query: above it the query is refused, not truncated
pub const MAX_DOCS: usize = 100_000;
/// documents per slice request (Elasticsearch's default index.max_result_window is 10 000; one
/// below it so a full page means documents arrived after the count, never a silent cut)
pub const PAGE: usize = 10_000;
pub const SLICE_DOCS: usize = PAGE - 1;

/// [lo, hi) of the time field to read for buckets ending start_ms..end_ms: the buckets' span plus
/// max_duration on the side requests reach in from.
pub fn read_range(
    start_ms: i64,
    end_ms: i64,
    step_ms: i64,
    max_duration_ms: i64,
    timestamp: Anchor,
) -> (i64, i64) {
    let (lo, hi) = (start_ms - step_ms, end_ms);
    match timestamp {
        Anchor::Start => (lo - max_duration_ms, hi),
        Anchor::End => (lo, hi + max_duration_ms),
    }
}

/// Contiguous time slices [lo, hi) of at most `cap` documents, from (bucket start, count) pairs
/// in ascending order. A single bucket over the cap is an error (Python's ValueError text).
pub fn plan_slices(
    buckets: &[(i64, i64)],
    step_ms: i64,
    cap: i64,
) -> Result<Vec<(i64, i64, i64)>, String> {
    let mut out = vec![];
    let (mut lo, mut n): (Option<i64>, i64) = (None, 0);
    for &(key, count) in buckets {
        if count > cap {
            return Err(format!(
                "{count} documents in one {step_ms} ms bucket (at most {cap})"
            ));
        }
        if let Some(l) = lo
            && n + count > cap
        {
            out.push((l, key, n));
            lo = None;
            n = 0;
        }
        if lo.is_none() {
            lo = Some(key);
        }
        n += count;
    }
    if let Some(l) = lo
        && n != 0
    {
        out.push((l, buckets[buckets.len() - 1].0 + step_ms, n));
    }
    Ok(out.into_iter().filter(|s| s.2 > 0).collect())
}

/// (start, end) in ms of each request.
pub fn spans(
    ts_ms: &[f64],
    duration: &[f64],
    unit_ms: f64,
    timestamp: Anchor,
) -> (Vec<f64>, Vec<f64>) {
    let d: Vec<f64> = duration.iter().map(|x| x * unit_ms).collect();
    match timestamp {
        Anchor::Start => (
            ts_ms.to_vec(),
            ts_ms.iter().zip(&d).map(|(t, d)| t + d).collect(),
        ),
        Anchor::End => (
            ts_ms.iter().zip(&d).map(|(t, d)| t - d).collect(),
            ts_ms.to_vec(),
        ),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InFlight {
    /// bucket END times with a value (the documents' coverage, see `derive`)
    pub ends: Vec<i64>,
    /// exact time average of the number in flight over [t − step, t)
    pub avg: Vec<f64>,
    pub min: Vec<f64>,
    pub max: Vec<f64>,
}

/// numpy's sort order: NaN last.
fn np_cmp(a: &f64, b: &f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        _ => a.partial_cmp(b).unwrap_or(Ordering::Equal),
    }
}

/// `np.searchsorted(a, t, "left")`: the number of elements < t.
fn left(a: &[f64], t: f64) -> usize {
    a.partition_point(|x| np_cmp(x, &t) == Ordering::Less)
}

/// `np.searchsorted(a, t, "right")`: the number of elements <= t.
fn right(a: &[f64], t: f64) -> usize {
    a.partition_point(|x| np_cmp(x, &t) != Ordering::Greater)
}

/// Per bucket [t − step, t) of `grid_ends`: the time average, min and max of the number of spans
/// [start, end) holding each instant. Buckets before the earliest start or after the latest end
/// are left out (outside the documents' coverage: unknown, not zero).
pub fn derive(start: &[f64], end: &[f64], grid_ends: &[i64], step_ms: i64) -> InFlight {
    if start.is_empty() || grid_ends.is_empty() {
        return InFlight::default();
    }
    // relative times keep the prefix sums exact enough
    let origin = (grid_ends[0] - step_ms) as f64;
    let mut s: Vec<f64> = start.iter().map(|x| x - origin).collect();
    let mut e: Vec<f64> = end.iter().map(|x| x - origin).collect();
    s.sort_by(np_cmp);
    e.sort_by(np_cmp);
    let cumsum = |v: &[f64]| {
        let mut out = Vec::with_capacity(v.len() + 1);
        out.push(0.0);
        let mut acc = 0.0;
        for x in v {
            acc += x;
            out.push(acc);
        }
        out
    };
    let (cs, ce) = (cumsum(&s), cumsum(&e));
    let integral = |t: f64| {
        let (ns, ne) = (left(&s, t), left(&e, t));
        ns as f64 * t - cs[ns] - (ne as f64 * t - ce[ne])
    };
    let level = |t: f64| right(&s, t) as i64 - right(&e, t) as i64;
    let (s0, e_last) = (s[0], e[e.len() - 1]);
    let mut events: Vec<f64> = s.iter().chain(&e).copied().collect();
    events.sort_by(np_cmp);
    events.dedup_by(|a, b| a == b);
    let at_events: Vec<i64> = events.iter().map(|&t| level(t)).collect();
    let mut out = InFlight::default();
    for &g in grid_ends {
        let b = g as f64 - origin;
        let a = b - step_ms as f64;
        if !(b > s0 && a < e_last) {
            continue;
        }
        out.ends.push(g);
        out.avg.push((integral(b) - integral(a)) / step_ms as f64);
        let lo = right(&events, a);
        let hi = left(&events, b);
        let first = level(a) as f64;
        let (mut mn, mut mx) = (first, first);
        if hi > lo {
            let seg = &at_events[lo..hi];
            let smin = *seg.iter().min().expect("non-empty") as f64;
            let smax = *seg.iter().max().expect("non-empty") as f64;
            mn = mn.min(smin);
            mx = mx.max(smax);
        }
        out.min.push(mn);
        out.max.push(mx);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 1000;
    const M: i64 = 60_000;

    fn close(a: &[f64], b: &[f64], tol: f64) {
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b) {
            assert!((x - y).abs() <= tol, "{a:?} != {b:?}");
        }
    }

    #[test]
    fn derive_is_the_exact_time_average_with_min_and_max() {
        let start = [500.0, 200.0, 1200.0];
        let end = [1500.0, 2700.0, 1300.0];
        let grid = [1000, 2000, 3000];
        let got = derive(&start, &end, &grid, S);
        close(&got.avg, &[1.3, 1.6, 0.7], 1e-12);
        assert_eq!(got.min, vec![0.0, 1.0, 0.0]);
        assert_eq!(got.max, vec![2.0, 3.0, 1.0]);
        assert_eq!(got.ends, grid.to_vec());
        let base = 1_700_000_000_000i64;
        let bs: Vec<f64> = start.iter().map(|x| x + base as f64).collect();
        let be: Vec<f64> = end.iter().map(|x| x + base as f64).collect();
        let bg: Vec<i64> = grid.iter().map(|x| x + base).collect();
        close(&derive(&bs, &be, &bg, S).avg, &[1.3, 1.6, 0.7], 1e-9);
        let grid: Vec<i64> = (1000..=6000).step_by(1000).collect();
        assert_eq!(
            derive(&[2500.0], &[3500.0], &grid, S).ends,
            vec![3000, 4000]
        );
    }

    #[test]
    fn spans_and_read_range_follow_the_timestamp_semantics() {
        assert_eq!(
            spans(&[10_000.0], &[2.0], 1e3, Anchor::Start),
            (vec![10_000.0], vec![12_000.0])
        );
        assert_eq!(
            spans(&[10_000.0], &[2.0], 1e3, Anchor::End),
            (vec![8_000.0], vec![10_000.0])
        );
        assert_eq!(
            read_range(10 * M, 20 * M, M, 5 * M, Anchor::Start),
            (4 * M, 20 * M)
        );
        assert_eq!(
            read_range(10 * M, 20 * M, M, 5 * M, Anchor::End),
            (9 * M, 25 * M)
        );
    }

    #[test]
    fn plan_slices_packs_buckets_under_the_cap() {
        let buckets = [(0, 4), (10, 4), (20, 3), (30, 0), (40, 9)];
        assert_eq!(
            plan_slices(&buckets, 10, 9).unwrap(),
            vec![(0, 20, 8), (20, 40, 3), (40, 50, 9)]
        );
        assert_eq!(
            plan_slices(&[(0, 10)], 10, 9).unwrap_err(),
            "10 documents in one 10 ms bucket (at most 9)"
        );
    }
}
