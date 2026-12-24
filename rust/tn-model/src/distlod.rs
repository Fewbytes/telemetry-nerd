//! Level of detail for distributions (port of `analysis/distlod.py`, spec §6.5). Counts are
//! additive: summing columns in time and merging adjacent value buckets is exact. Merged
//! buckets are unions of whole source buckets.

use std::cmp::Ordering;
use std::collections::HashMap;

use crate::distribution::{BucketScheme, ColumnRow, DistRow};
use crate::error::{Result, ValueError};
use crate::pytext::{floordiv, kahan_sum};
use crate::quantiles::pl_cmp;
use crate::time::round_half_even;

pub const PX_PER_COLUMN: i64 = 2;
pub const PX_PER_ROW: i64 = 4;
pub const PX_PER_CELL: i64 = PX_PER_COLUMN * PX_PER_ROW;
pub const FACET_HEIGHT_SINGLE: i64 = 260;
pub const FACET_HEIGHT_MULTI: i64 = 140;
pub const HIST_PX_PER_BAR: i64 = 3;

/// A column of `rebucket_time`: `COLUMN_SCHEMA` plus `cover`, the source columns with data.
#[derive(Clone, Debug, PartialEq)]
pub struct CoverColumn {
    pub ts_ms: i64,
    pub series_id: String,
    pub n: f64,
    pub cover: i64,
}

fn end_of(ts: i64, k: i64) -> i64 {
    floordiv(ts + k - 1, k) * k
}

fn key_cmp(a: &DistRow, b: &DistRow) -> Ordering {
    a.series_id
        .cmp(&b.series_id)
        .then(a.ts_ms.cmp(&b.ts_ms))
        .then(pl_cmp(a.bucket_lo, b.bucket_lo))
        .then(pl_cmp(a.bucket_hi, b.bucket_hi))
}

/// polars groups float keys by value with -0.0 == 0.0 and every NaN equal.
fn fkey(x: f64) -> u64 {
    if x.is_nan() {
        f64::NAN.to_bits()
    } else if x == 0.0 {
        0
    } else {
        x.to_bits()
    }
}

/// `group_by([series_id, ts_ms, bucket_lo, bucket_hi]).agg(count.sum()).sort(keys)`.
fn sum_by_keys(rows: impl IntoIterator<Item = DistRow>) -> Vec<DistRow> {
    let mut at: HashMap<(String, i64, u64, u64), usize> = HashMap::new();
    let mut groups: Vec<(DistRow, Vec<f64>)> = vec![];
    for r in rows {
        let k = (
            r.series_id.clone(),
            r.ts_ms,
            fkey(r.bucket_lo),
            fkey(r.bucket_hi),
        );
        match at.get(&k) {
            Some(&i) => groups[i].1.push(r.count),
            None => {
                at.insert(k, groups.len());
                let c = r.count;
                groups.push((r, vec![c]));
            }
        }
    }
    let mut out: Vec<DistRow> = groups
        .into_iter()
        .map(|(mut r, cs)| {
            r.count = kahan_sum(cs);
            r
        })
        .collect();
    out.sort_by(key_cmp);
    out
}

/// Columns end at multiples of new_step_ms (as resample.rebucket); counts, n and cover summed.
pub fn rebucket_time(
    rows: &[DistRow],
    cols: &[CoverColumn],
    new_step_ms: i64,
) -> (Vec<DistRow>, Vec<CoverColumn>) {
    let k = new_step_ms;
    let rows = sum_by_keys(rows.iter().map(|r| DistRow {
        ts_ms: end_of(r.ts_ms, k),
        ..r.clone()
    }));
    let mut at: HashMap<(String, i64), usize> = HashMap::new();
    let mut groups: Vec<(String, i64, Vec<f64>, i64)> = vec![];
    for c in cols {
        let key = (c.series_id.clone(), end_of(c.ts_ms, k));
        match at.get(&key) {
            Some(&i) => {
                groups[i].2.push(c.n);
                groups[i].3 += c.cover;
            }
            None => {
                at.insert(key.clone(), groups.len());
                groups.push((key.0, key.1, vec![c.n], c.cover));
            }
        }
    }
    let mut out: Vec<CoverColumn> = groups
        .into_iter()
        .map(|(series_id, ts_ms, ns, cover)| CoverColumn {
            ts_ms,
            series_id,
            n: kahan_sum(ns),
            cover,
        })
        .collect();
    out.sort_by(|a, b| a.series_id.cmp(&b.series_id).then(a.ts_ms.cmp(&b.ts_ms)));
    (rows, out)
}

type Mapping = Option<Vec<(f64, f64)>>;

const INDEX_ERROR: &str = "list index out of range";

fn edge_mapping(lo: &[f64], hi: &[f64], edges: &[f64], max_rows: i64) -> Result<(Mapping, i64)> {
    let n_finite = edges.len() as i64 - 1;
    if n_finite < 1 {
        return Ok((None, 1));
    }
    let m = (n_finite as f64 / max_rows as f64).ceil() as i64;
    if m <= 1 {
        return Ok((None, 1));
    }
    let mut kept: Vec<f64> = edges.iter().step_by(m as usize).copied().collect();
    if kept[kept.len() - 1] != edges[edges.len() - 1] {
        kept.push(edges[edges.len() - 1]);
    }
    let mut out = vec![];
    for (&low, &high) in lo.iter().zip(hi) {
        if !(low.is_finite() && high.is_finite()) {
            out.push((low, high));
            continue;
        }
        let x = high - 1e-12 * high.abs();
        let j = kept.partition_point(|e| *e < x); // bisect_left
        if j >= kept.len() {
            return Err(ValueError::new(INDEX_ERROR));
        }
        let before = if j == 0 {
            kept[kept.len() - 1]
        } else {
            kept[j - 1]
        }; // kept[-1]
        out.push((before, kept[j]));
    }
    Ok((Some(out), m))
}

fn native_mapping(lo: &[f64], hi: &[f64], max_rows: i64) -> (Mapping, i64) {
    let spec: Vec<Option<i64>> = lo
        .iter()
        .zip(hi)
        .map(|(&low, &high)| {
            let ok = low > 0.0 && high.is_finite() && high > low;
            ok.then(|| round_half_even(-(high / low).log2().log2()) as i64)
        })
        .collect();
    let known: Vec<i64> = spec.iter().flatten().copied().collect();
    if known.is_empty() {
        return (None, 1);
    }
    let (fine, coarse) = (
        *known.iter().max().expect("known"),
        *known.iter().min().expect("known"),
    );
    let scale = 2f64.powi(fine as i32);
    let idx: Vec<Option<i64>> = hi
        .iter()
        .zip(&spec)
        .map(|(&high, s)| s.map(|_| round_half_even(high.log2() * scale) as i64))
        .collect();
    let finite: Vec<i64> = idx.iter().flatten().copied().collect();
    let unit = 1i64 << (fine - coarse);
    let span = floordiv(
        finite.iter().max().expect("finite") - finite.iter().min().expect("finite"),
        unit,
    ) + 1;
    let m = 1i64 << 0f64.max(1f64.max(span as f64 / max_rows as f64).log2().ceil()) as i64;
    if m == 1 {
        return (None, 1);
    }
    let width = m * unit;
    let out = lo
        .iter()
        .zip(hi)
        .zip(&idx)
        .map(|((&low, &high), i)| match i {
            None => (low, high),
            Some(i) => {
                let u = -floordiv(-i, width) * width;
                (
                    2f64.powf((u - width) as f64 / scale),
                    2f64.powf(u as f64 / scale),
                )
            }
        })
        .collect();
    (Some(out), m)
}

fn vm_mapping(lo: &[f64], hi: &[f64], per_decade: i64, max_rows: i64) -> (Mapping, i64) {
    let idx: Vec<Option<i64>> = lo
        .iter()
        .zip(hi)
        .map(|(&low, &high)| {
            (low > 0.0 && high.is_finite())
                .then(|| round_half_even(high.log10() * per_decade as f64) as i64)
        })
        .collect();
    let finite: Vec<i64> = idx.iter().flatten().copied().collect();
    if finite.is_empty() {
        return (None, 1);
    }
    let range = finite.iter().max().expect("finite") - finite.iter().min().expect("finite") + 1;
    let m = (range as f64 / max_rows as f64).ceil() as i64;
    if m <= 1 {
        return (None, 1);
    }
    let pd = per_decade as f64;
    let out = lo
        .iter()
        .zip(hi)
        .zip(&idx)
        .map(|((&low, &high), i)| match i {
            None => (low, high),
            Some(i) => {
                let u = -floordiv(-i, m) * m;
                (10f64.powf((u - m) as f64 / pd), 10f64.powf(u as f64 / pd))
            }
        })
        .collect();
    (Some(out), m)
}

fn mapping(lo: &[f64], hi: &[f64], scheme: &BucketScheme, max_rows: i64) -> Result<(Mapping, i64)> {
    match scheme.kind.as_str() {
        "classic" | "custom" => edge_mapping(lo, hi, &scheme.edges, max_rows),
        "native" => Ok(native_mapping(lo, hi, max_rows)),
        "vmrange" if scheme.per_decade.is_some_and(|p| p != 0) => {
            Ok(vm_mapping(lo, hi, scheme.per_decade.unwrap_or(0), max_rows))
        }
        _ => Ok((None, 1)),
    }
}

/// Merge adjacent value buckets so each series has at most ~max_rows finite buckets. Errors
/// where Python raises IndexError (a finite bucket above the scheme's last edge).
pub fn merge_values(
    rows: &[DistRow],
    scheme: &BucketScheme,
    max_rows: i64,
) -> Result<(Vec<DistRow>, i64)> {
    if rows.is_empty() || max_rows < 1 {
        return Ok((rows.to_vec(), 1));
    }
    let mut order: Vec<&str> = vec![];
    let mut parts: HashMap<&str, Vec<&DistRow>> = HashMap::new();
    for r in rows {
        let e = parts.entry(r.series_id.as_str()).or_default();
        if e.is_empty() {
            order.push(r.series_id.as_str());
        }
        e.push(r);
    }
    let (mut factor, mut changed) = (1i64, false);
    let mut merged: Vec<DistRow> = vec![];
    for sid in order {
        let part = &parts[sid];
        let lo: Vec<f64> = part.iter().map(|r| r.bucket_lo).collect();
        let hi: Vec<f64> = part.iter().map(|r| r.bucket_hi).collect();
        let (mapped, m) = mapping(&lo, &hi, scheme, max_rows)?;
        factor = factor.max(m);
        match mapped {
            Some(mp) => {
                changed = true;
                merged.extend(part.iter().zip(mp).map(|(r, (a, b))| DistRow {
                    bucket_lo: a,
                    bucket_hi: b,
                    ..(*r).clone()
                }));
            }
            None => merged.extend(part.iter().map(|r| (*r).clone())),
        }
    }
    if !changed {
        return Ok((rows.to_vec(), 1));
    }
    Ok((sum_by_keys(merged), factor))
}

/// One series' histogram over a window (`window_histogram`).
#[derive(Clone, Debug, PartialEq)]
pub struct WindowHist {
    pub start_ms: i64,
    pub end_ms: i64,
    pub n: f64,
    pub columns: i64,
    pub lo: Vec<f64>,
    pub hi: Vec<f64>,
    pub c: Vec<f64>,
}

/// Sum whole columns (ts - step, ts] that overlap [start, end], per series (sorted by id).
pub fn window_histogram(
    rows: &[DistRow],
    cols: &[ColumnRow],
    step_ms: i64,
    start_ms: i64,
    end_ms: i64,
) -> Vec<(String, WindowHist)> {
    let inside = |ts: i64| ts > start_ms && ts - step_ms < end_ms;
    let mut by_sid: HashMap<&str, (Vec<f64>, i64, i64, i64)> = HashMap::new();
    for c in cols.iter().filter(|c| inside(c.ts_ms)) {
        let e = by_sid
            .entry(c.series_id.as_str())
            .or_insert((vec![], 0, i64::MAX, i64::MIN));
        e.0.push(c.n);
        e.1 += 1;
        e.2 = e.2.min(c.ts_ms);
        e.3 = e.3.max(c.ts_ms);
    }
    // group (sid, lo, hi) -> counts in row order
    let mut at: HashMap<(&str, u64, u64), usize> = HashMap::new();
    let mut groups: Vec<(&str, f64, f64, Vec<f64>)> = vec![];
    for r in rows.iter().filter(|r| inside(r.ts_ms)) {
        let k = (r.series_id.as_str(), fkey(r.bucket_lo), fkey(r.bucket_hi));
        match at.get(&k) {
            Some(&i) => groups[i].3.push(r.count),
            None => {
                at.insert(k, groups.len());
                groups.push((
                    r.series_id.as_str(),
                    r.bucket_lo,
                    r.bucket_hi,
                    vec![r.count],
                ));
            }
        }
    }
    let mut summed: Vec<(&str, f64, f64, f64)> = groups
        .into_iter()
        .map(|(s, lo, hi, cs)| (s, lo, hi, kahan_sum(cs)))
        .collect();
    summed.sort_by(|a, b| a.0.cmp(b.0).then(pl_cmp(a.2, b.2)).then(pl_cmp(a.1, b.1)));
    let mut sids: Vec<&str> = by_sid.keys().copied().collect();
    sids.sort();
    sids.into_iter()
        .map(|sid| {
            let (ns, len, first, last) = &by_sid[sid];
            let mine: Vec<&(&str, f64, f64, f64)> = summed.iter().filter(|g| g.0 == sid).collect();
            (
                sid.to_string(),
                WindowHist {
                    start_ms: first - step_ms,
                    end_ms: *last,
                    n: kahan_sum(ns.iter().copied()),
                    columns: *len,
                    lo: mine.iter().map(|g| g.1).collect(),
                    hi: mine.iter().map(|g| g.2).collect(),
                    c: mine.iter().map(|g| g.3).collect(),
                },
            )
        })
        .collect()
}
