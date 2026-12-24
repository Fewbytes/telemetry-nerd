//! bucket_state: per series and bucket, how much of the expected data arrived and whether it can
//! be trusted (port of `model/bucket_state.py`, spec 2026-10-02 §5). Computed on read from bucket
//! counts; never stored.
//!
//! The polars pipeline becomes per-series loops over the series' grid rows. A frame of
//! `STATE_SCHEMA` is a `Vec<StateRow>` in the frame's row order (`compute` and `coarsen`: sorted by
//! series id, then ts). Polars semantics this mirrors on purpose: comparisons order NaN above every
//! number, `min/max_horizontal` skip NaN, quantiles are polars' "nearest", medians interpolate as
//! `bottom + 0.5 * (top - bottom)`, group sums are Kahan-compensated in row order, and the UInt32
//! products polars forms (`count * step`) wrap as polars' do.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::error::{Result, ValueError};
use crate::pyjson::repr_str;
use crate::series::{Bucket, FailedSpan};

/// Bucket states (`State(IntEnum)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum State {
    Ok = 0,
    Partial = 1,
    /// alive, no samples (also: silent after the last sample)
    Empty = 2,
    /// before the first sample in the window: not alive yet
    Absent = 3,
    /// fetch failed / source cannot tell
    Unknown = 4,
    /// silence after a staleness marker ended the series
    Suspect = 5,
}

impl State {
    pub const fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(code: u8) -> Option<State> {
        Some(match code {
            0 => State::Ok,
            1 => State::Partial,
            2 => State::Empty,
            3 => State::Absent,
            4 => State::Unknown,
            5 => State::Suspect,
            _ => return None,
        })
    }

    /// The Python member name (`State.OK.name`).
    pub fn name(self) -> &'static str {
        match self {
            State::Ok => "OK",
            State::Partial => "PARTIAL",
            State::Empty => "EMPTY",
            State::Absent => "ABSENT",
            State::Unknown => "UNKNOWN",
            State::Suspect => "SUSPECT",
        }
    }
}

const OK: u8 = State::Ok as u8;
const PARTIAL: u8 = State::Partial as u8;
const EMPTY: u8 = State::Empty as u8;
const ABSENT: u8 = State::Absent as u8;
const UNKNOWN: u8 = State::Unknown as u8;
const SUSPECT: u8 = State::Suspect as u8;

/// Bucket flags (`Flag(IntFlag)`), as the `u16` bits of `StateRow::flags`.
pub struct Flag;

impl Flag {
    pub const NONE: u16 = 0;
    /// the bucket window held a counter reset (OK/PARTIAL kept)
    pub const RESET: u16 = 1;
    pub const INTERVAL_CHANGE: u16 = 2;
    pub const STALE_MARKER: u16 = 4;
    /// the expression's counts are subquery evaluations, not samples (UNKNOWN)
    pub const SOURCE_FILLED: u16 = 8;
    /// value right after a gap is computed from the sample before it (OK/PARTIAL)
    pub const POST_GAP: u16 = 16;
    /// a skipped bucket of a cadence a little slower than the step or a loss (UNKNOWN)
    pub const CADENCE: u16 = 32;
    /// an EMPTY bucket in a silence bounded by samples and long enough to be a rejoin
    pub const LEFT_AND_REJOINED: u16 = 64;
    /// data the caller supplied (plot_data, plot_csv)
    pub const SUPPLIED: u16 = 128;
}

pub const PARTIAL_RATIO: f64 = 0.9;
pub const COUNT_SLACK: f64 = 0.1;
pub const CHANGE_RATIO: f64 = 2.0;
pub const CHANGE_MIN_BUCKETS: usize = 3;
pub const CHANGE_WINDOW: usize = 5;
pub const LOCAL_GAPS: usize = 16;
pub const LOCAL_MIN_GAPS: f64 = 2.0;
pub const HOLE_RATIO: f64 = 2.0;
pub const SLOW_MIN_LONG: f64 = 2.0;
pub const SLOW_MARGIN: f64 = 1.25;
pub const BASELINE_PASSES: usize = 2;
pub const SLOW_MISS_RATIO: f64 = 1.5;
pub const SPILL_RATE: (f64, f64) = (0.8, 1.2);
pub const LATTICE_MIN: f64 = 4.0;
pub const LATTICE_SPACINGS: usize = 4;
pub const LATTICE_SLACK: f64 = 2.0;
pub const LATTICE_SPREAD: f64 = 0.25;
pub const LATTICE_MATCH: f64 = 0.05;
pub const LATTICE_MATCH_CONFIGURED: f64 = 0.01;
/// Silence this long or longer may be the series leaving and rejoining (Prometheus' default
/// lookback delta).
pub const LONG_GAP_MS: i64 = 300_000;
/// `round(LONG_GAP_MS / 60_000)`
pub const REJOIN_INTERVALS: i64 = 5;

/// One row of `STATE_SCHEMA` (ts_ms Int64, series_id String, observed/expected Float64, state
/// UInt8, flags UInt16). observed/expected are never null.
#[derive(Clone, Debug, PartialEq)]
pub struct StateRow {
    pub ts_ms: i64,
    pub series_id: String,
    pub observed: f64,
    pub expected: f64,
    pub state: u8,
    pub flags: u16,
}

/// One row of `GROUP_SCHEMA` (`merge`'s output).
#[derive(Clone, Debug, PartialEq)]
pub struct GroupRow {
    pub ts_ms: i64,
    pub group: String,
    pub alive: i32,
    pub reporting: i32,
    pub observed: f64,
    pub expected: f64,
    pub state: u8,
    pub flags: u16,
    /// ids of the group's EMPTY members, sorted
    pub silent: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Samples,
    Presence,
}

/// `compute`'s keyword arguments, with the Python defaults from `ComputeOptions::new`.
#[derive(Clone, Debug)]
pub struct ComputeOptions {
    pub start_ms: i64,
    pub end_ms: i64,
    pub step_ms: i64,
    pub resolution_ms: i64,
    pub mode: Mode,
    pub failed: Vec<FailedSpan>,
    pub source_filled: bool,
    pub post_gap_buckets: i64,
    pub interval_known: bool,
    pub interval_by_series_ms: Option<HashMap<String, i64>>,
    pub lattice_match: f64,
    pub stale_ended: Vec<String>,
    pub reset_cells: Vec<(String, i64)>,
    pub slots: Option<Vec<i64>>,
}

impl ComputeOptions {
    pub fn new(start_ms: i64, end_ms: i64, step_ms: i64, resolution_ms: i64, mode: Mode) -> Self {
        ComputeOptions {
            start_ms,
            end_ms,
            step_ms,
            resolution_ms,
            mode,
            failed: Vec::new(),
            source_filled: false,
            post_gap_buckets: 0,
            interval_known: false,
            interval_by_series_ms: None,
            lattice_match: LATTICE_MATCH,
            stale_ended: Vec::new(),
            reset_cells: Vec::new(),
            slots: None,
        }
    }
}

/// Bucket end timestamps: multiples of step within [start, end], inclusive.
pub fn grid(start_ms: i64, end_ms: i64, step_ms: i64) -> Vec<i64> {
    let first = -((-start_ms).div_euclid(step_ms)) * step_ms;
    let mut out = Vec::new();
    let mut t = first;
    while t <= end_ms {
        out.push(t);
        t += step_ms;
    }
    out
}

/// bucket_state of data the caller supplied: per series (in the given order) and slot, OK with
/// observed 1 where a value (non-null avg, NaN included) was given, EMPTY with observed 0 where
/// none was; every row flagged SUPPLIED.
pub fn supplied(buckets: &[Bucket], series_ids: &[String], slots: &[i64]) -> Vec<StateRow> {
    let have: HashSet<(&str, i64)> = buckets
        .iter()
        .filter(|b| b.avg.is_some())
        .map(|b| (b.series_id.as_str(), b.ts_ms))
        .collect();
    let mut out = Vec::with_capacity(series_ids.len() * slots.len());
    for sid in series_ids {
        for &ts in slots {
            let seen = have.contains(&(sid.as_str(), ts));
            out.push(StateRow {
                ts_ms: ts,
                series_id: sid.clone(),
                observed: if seen { 1.0 } else { 0.0 },
                expected: 1.0,
                state: if seen { OK } else { EMPTY },
                flags: Flag::SUPPLIED,
            });
        }
    }
    out
}

/// `short(observed, expected)`: below expected by more than jitter.
pub fn short(observed: f64, expected: f64) -> bool {
    let tolerance = fmax(1.0, (1.0 - PARTIAL_RATIO) * expected) + COUNT_SLACK;
    lt(observed, expected - tolerance)
}

// ---- polars-semantics helpers ---------------------------------------------------------------

/// Polars' float order: NaN above every number and equal to itself.
fn fcmp(a: f64, b: f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        _ => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
    }
}

fn lt(a: f64, b: f64) -> bool {
    fcmp(a, b) == Ordering::Less
}
fn le(a: f64, b: f64) -> bool {
    fcmp(a, b) != Ordering::Greater
}
fn gt(a: f64, b: f64) -> bool {
    fcmp(a, b) == Ordering::Greater
}
fn ge(a: f64, b: f64) -> bool {
    fcmp(a, b) != Ordering::Less
}

/// `max_horizontal` of two non-null floats (NaN skipped).
fn fmax(a: f64, b: f64) -> f64 {
    a.max(b)
}
fn fmin(a: f64, b: f64) -> f64 {
    a.min(b)
}

/// `clip(lower_bound=lo)`.
fn clip_lower(x: f64, lo: f64) -> f64 {
    if lt(x, lo) { lo } else { x }
}

/// Group sum as polars' group_by aggregation computes it: Kahan-compensated, in row order.
pub(crate) fn kahan<I: IntoIterator<Item = f64>>(xs: I) -> f64 {
    let (mut s, mut c) = (0.0f64, 0.0f64);
    for x in xs {
        let y = x - c;
        let t = s + y;
        c = (t - s) - y;
        s = t;
    }
    s
}

fn sorted(mut v: Vec<f64>) -> Vec<f64> {
    v.sort_by(|a, b| fcmp(*a, *b));
    v
}

/// Polars `quantile(q)` (interpolation "nearest") of non-null values.
fn quantile_nearest(v: Vec<f64>, q: f64) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    let v = sorted(v);
    let idx = (((v.len() - 1) as f64) * q).round() as usize;
    Some(v[idx.min(v.len() - 1)])
}

/// Polars `median()` (linear interpolation) of non-null values.
fn median(v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    let v = sorted(v);
    let float_idx = ((v.len() - 1) as f64) * 0.5;
    let idx = float_idx as usize;
    if idx + 1 >= v.len() || float_idx == idx as f64 {
        return Some(v[idx]);
    }
    let (bottom, top) = (v[idx], v[idx + 1]);
    if bottom == top {
        return Some(bottom);
    }
    Some((float_idx - idx as f64) * (top - bottom) + bottom)
}

/// `rolling_median(window_size=2 * half + 1, center=True, min_samples=1)`: nulls skipped.
fn rolling_median_center(v: &[Option<f64>], half: usize) -> Vec<Option<f64>> {
    let n = v.len();
    (0..n)
        .map(|j| {
            let lo = j.saturating_sub(half);
            let hi = (j + half).min(n.saturating_sub(1));
            median(v[lo..=hi].iter().flatten().copied().collect())
        })
        .collect()
}

/// A polars UInt32 count times an integer literal: UInt32 arithmetic (wrapping) when the literal
/// fits, Int64 otherwise.
fn count_times(count: u32, k: i64) -> f64 {
    if (0..=u32::MAX as i64).contains(&k) {
        count.wrapping_mul(k as u32) as f64
    } else {
        (count as i64).wrapping_mul(k) as f64
    }
}

// ---- compute --------------------------------------------------------------------------------

/// Per-series grid rows during `compute` (polars' frame, one series' slice of it).
struct Ser {
    sid: String,
    ts: Vec<i64>,
    obs: Vec<f64>,
    unk: Vec<bool>,
    first_seen: Option<i64>,
    last_seen: Option<i64>,
    expected: Vec<f64>,
    slow: Vec<bool>,
    missed: Vec<bool>,
    undet: Vec<bool>,
    interval: Vec<f64>,
    state: Vec<u8>,
    flags: Vec<u16>,
}

impl Ser {
    fn alive(&self, i: usize) -> bool {
        self.first_seen.is_some_and(|f| self.ts[i] >= f)
    }
}

/// Bucket states of `series_ids` over the grid (or `slots`): rows sorted by series id, then ts.
/// The ValueErrors are Python's: `slots` outside presence mode, and repeated (series_id, ts_ms)
/// rows in `buckets`. `series_ids` (and `slots`) are taken as unique, as callers pass them.
pub fn compute(
    buckets: &[Bucket],
    series_ids: &[String],
    o: &ComputeOptions,
) -> Result<Vec<StateRow>> {
    if o.slots.is_some() && o.mode != Mode::Presence {
        return Err(ValueError::new(
            "bucket_state slots (a calendar cadence) need mode='presence': sample counts are judged per fixed step",
        ));
    }
    let mut ts: Vec<i64> = match &o.slots {
        Some(s) => s.clone(),
        None => grid(o.start_ms, o.end_ms, o.step_ms),
    };
    if ts.is_empty() || series_ids.is_empty() {
        return Ok(Vec::new());
    }
    ts.sort();
    let mut counts: HashMap<(&str, i64), usize> = HashMap::new();
    for b in buckets {
        *counts.entry((b.series_id.as_str(), b.ts_ms)).or_insert(0) += 1;
    }
    if let Some(first) = buckets
        .iter()
        .find(|b| counts[&(b.series_id.as_str(), b.ts_ms)] > 1)
    {
        let n = counts.values().filter(|&&c| c > 1).count();
        return Err(ValueError::new(format!(
            "bucket_state needs one row per (series_id, ts_ms); {n} bucket(s) are repeated, e.g. ({}, {})",
            repr_str(&first.series_id),
            first.ts_ms
        )));
    }
    let seen: HashMap<(&str, i64), f64> = buckets
        .iter()
        .filter_map(|b| {
            let v = match o.mode {
                Mode::Samples => b.count.map(|c| c as f64),
                Mode::Presence => Some(if b.avg.is_some_and(|a| !a.is_nan()) {
                    1.0
                } else {
                    0.0
                }),
            };
            v.map(|v| ((b.series_id.as_str(), b.ts_ms), v))
        })
        .collect();
    let spans = merge_spans(&o.failed);
    let mut sids: Vec<&String> = series_ids.iter().collect();
    sids.sort();
    let step = o.step_ms;
    let mut sers: Vec<Ser> = sids
        .iter()
        .map(|sid| {
            let obs: Vec<f64> = ts
                .iter()
                .map(|&t| seen.get(&(sid.as_str(), t)).copied().unwrap_or(0.0))
                .collect();
            let unk: Vec<bool> = ts
                .iter()
                .map(|&t| in_spans(&spans, t) || o.source_filled)
                .collect();
            let pos: Vec<i64> = ts
                .iter()
                .zip(&obs)
                .filter(|(_, v)| gt(**v, 0.0))
                .map(|(t, _)| *t)
                .collect();
            let n = ts.len();
            Ser {
                sid: (*sid).clone(),
                first_seen: pos.iter().min().copied(),
                last_seen: pos.iter().max().copied(),
                ts: ts.clone(),
                obs,
                unk,
                expected: vec![1.0; n],
                slow: vec![false; n],
                missed: vec![true; n],
                undet: vec![false; n],
                interval: vec![step as f64; n],
                state: vec![0; n],
                flags: vec![0; n],
            }
        })
        .collect();
    if o.mode == Mode::Samples {
        let confirm: Option<Vec<Option<i64>>> = if !o.interval_known {
            None
        } else {
            Some(
                sers.iter()
                    .map(|s| match &o.interval_by_series_ms {
                        None => Some(o.resolution_ms),
                        Some(m) => m.get(&s.sid).copied(),
                    })
                    .collect(),
            )
        };
        cadence(&mut sers, step, confirm.as_deref(), o.lattice_match);
    }
    let stale: HashSet<&str> = o.stale_ended.iter().map(String::as_str).collect();
    for s in sers.iter_mut() {
        for i in 0..s.ts.len() {
            let unknown = s.unk[i] || s.undet[i];
            let st = if unknown {
                UNKNOWN
            } else if s.first_seen.is_some_and(|f| s.ts[i] < f) {
                ABSENT
            } else if s.obs[i] == 0.0 {
                if s.missed[i] { EMPTY } else { OK }
            } else if s.slow[i] {
                OK
            } else if short(s.obs[i], s.expected[i]) {
                PARTIAL
            } else {
                OK
            };
            s.state[i] = st;
            if unknown {
                s.obs[i] = 0.0;
                s.expected[i] = 0.0;
            }
            if st == EMPTY
                && stale.contains(s.sid.as_str())
                && s.last_seen.is_some_and(|l| s.ts[i] > l)
            {
                s.state[i] = SUSPECT;
            }
        }
        let rejoin = rejoined(s, step, o.mode);
        for i in 0..s.ts.len() {
            let mut f = if o.source_filled {
                Flag::SOURCE_FILLED
            } else {
                0
            };
            if rejoin[i] {
                f |= Flag::LEFT_AND_REJOINED;
            }
            if s.undet[i] {
                f |= Flag::CADENCE;
            }
            if s.state[i] == SUSPECT {
                f |= Flag::STALE_MARKER;
            }
            s.flags[i] = f;
        }
        if o.mode == Mode::Samples && !o.source_filled {
            let by_gap = s.slow.iter().any(|&b| b);
            gap_interval_change(s, by_gap);
            if step >= o.resolution_ms {
                interval_change(s, by_gap);
            }
        }
    }
    if !o.reset_cells.is_empty() {
        let marked: HashSet<(&str, i64)> = o
            .reset_cells
            .iter()
            .map(|(s, t)| (s.as_str(), *t))
            .collect();
        for s in sers.iter_mut() {
            for i in 0..s.ts.len() {
                if marked.contains(&(s.sid.as_str(), s.ts[i])) {
                    s.flags[i] |= Flag::RESET;
                }
            }
        }
    }
    if o.post_gap_buckets > 0 {
        for s in sers.iter_mut() {
            let (mut gap_no, mut pos) = (0i64, 0i64);
            for i in 0..s.ts.len() {
                let is_gap = s.state[i] == EMPTY || s.state[i] == UNKNOWN;
                if is_gap {
                    gap_no += 1;
                    pos = 0;
                } else {
                    pos += 1;
                }
                // (pos within the run of rows sharing `gap_no`; before the first gap it counts
                // from the series' first row, which `gap_no > 0` excludes)
                if !is_gap && gap_no > 0 && s.state[i] != ABSENT && pos <= o.post_gap_buckets {
                    s.flags[i] |= Flag::POST_GAP;
                }
            }
        }
    }
    let mut out = Vec::with_capacity(sers.len() * ts.len());
    for s in sers {
        for i in 0..s.ts.len() {
            out.push(StateRow {
                ts_ms: s.ts[i],
                series_id: s.sid.clone(),
                observed: s.obs[i],
                expected: s.expected[i],
                state: s.state[i],
                flags: s.flags[i],
            });
        }
    }
    Ok(out)
}

/// Failed spans as sorted, disjoint inclusive ranges.
fn merge_spans(failed: &[FailedSpan]) -> Vec<(i64, i64)> {
    let mut v: Vec<(i64, i64)> = failed.iter().map(|f| (f.start_ms, f.end_ms)).collect();
    v.sort();
    let mut out: Vec<(i64, i64)> = Vec::new();
    for (a, b) in v {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// The as-of (backward) join: the last span starting at or before `t` holds it.
fn in_spans(spans: &[(i64, i64)], t: i64) -> bool {
    let k = spans.partition_point(|s| s.0 <= t);
    k > 0 && t <= spans[k - 1].1
}

/// `_rejoined`: EMPTY buckets in a silence bounded by samples and at least
/// max(LONG_GAP_MS, REJOIN_INTERVALS x the interval) long (counted as 0 buckets x step).
fn rejoined(s: &Ser, step: i64, mode: Mode) -> Vec<bool> {
    let n = s.ts.len();
    let sampled: Vec<bool> = (0..n)
        .map(|i| gt(s.obs[i], 0.0) && s.state[i] != UNKNOWN)
        .collect();
    let mut seg = vec![0i32; n];
    let mut acc = 0i32;
    for i in 0..n {
        acc += sampled[i] as i32;
        seg[i] = acc;
    }
    let max_seg = acc;
    let mut out = vec![false; n];
    let mut i = 0;
    while i < n {
        let mut j = i;
        while j < n && seg[j] == seg[i] {
            j += 1;
        }
        let k = seg[i];
        if k > 0 && k < max_seg {
            let any_unknown = (i..j).any(|r| s.state[r] == UNKNOWN);
            let silent = (i..j).filter(|&r| !sampled[r]).count() as u32;
            let need = (i..j)
                .filter(|&r| !sampled[r])
                .map(|r| {
                    let interval = if mode == Mode::Samples {
                        s.interval[r]
                    } else {
                        step as f64
                    };
                    fmax(LONG_GAP_MS as f64, REJOIN_INTERVALS as f64 * interval)
                })
                .reduce(f64::max);
            if let Some(need) = need
                && !any_unknown
                && ge(count_times(silent, step), need)
            {
                for (r, slot) in out.iter_mut().enumerate().take(j).skip(i) {
                    *slot = s.state[r] == EMPTY;
                }
            }
        }
        i = j;
    }
    out
}

/// Per non-zero bucket estimates of `_local_interval`.
struct Est {
    interval: Vec<f64>,
    sl: Vec<bool>,
    it: Vec<f64>,
    slt: Vec<bool>,
    gi: f64,
}

/// A one-sided neighbourhood's sums (`_{x}G`, `_{x}C`, `_{x}L`, `_{x}N`; null where absent).
#[derive(Clone, Copy)]
struct Side {
    g: Option<f64>,
    c: Option<f64>,
    l: Option<f64>,
    n: Option<f64>,
}

struct SideCols {
    valid: bool,
    i: Option<f64>,
    slow: bool,
}

fn side_cols(x: Side, min_gaps: f64, step: i64) -> SideCols {
    let valid = x.n.is_some_and(|n| ge(n, min_gaps)) && x.c.is_some_and(|c| gt(c, 0.0));
    let i = if valid {
        Some(x.g.unwrap_or(f64::NAN) / x.c.unwrap_or(f64::NAN))
    } else {
        None
    };
    let slow = valid
        && i.is_some_and(|i| gt(i, SLOW_MARGIN * step as f64))
        && x.l.is_some_and(|l| ge(l, SLOW_MIN_LONG));
    SideCols { valid, i, slow }
}

fn local_interval(c: &[f64], g: &[Option<f64>], step: i64) -> Est {
    let m = c.len();
    let k = LOCAL_GAPS;
    let stepf = step as f64;
    let med = rolling_median_center(g, k);
    let kept: Vec<bool> = (0..m)
        .map(|j| matches!((g[j], med[j]), (Some(gj), Some(md)) if le(gj, HOLE_RATIO * md)))
        .collect();
    // parts G, C, L, N
    let parts: [Vec<f64>; 4] = [
        (0..m)
            .map(|j| if kept[j] { g[j].unwrap_or(0.0) } else { 0.0 })
            .collect(),
        (0..m).map(|j| if kept[j] { c[j] } else { 0.0 }).collect(),
        (0..m)
            .map(|j| (kept[j] && g[j].is_some_and(|gj| gt(gj, stepf))) as u8 as f64)
            .collect(),
        (0..m).map(|j| kept[j] as u8 as f64).collect(),
    ];
    let glob: Vec<f64> = parts.iter().map(|p| kahan(p.iter().copied())).collect();
    let typ = median(c.to_vec()).unwrap_or(f64::NAN);
    let cums: Vec<Vec<f64>> = parts
        .iter()
        .map(|p| {
            let mut acc = 0.0;
            p.iter()
                .map(|v| {
                    acc += v;
                    acc
                })
                .collect()
        })
        .collect();
    let b_of = |p: usize, j: usize| cums[p][j] - if j >= k { cums[p][j - k] } else { 0.0 };
    let a_of = |p: usize, j: usize| {
        (if j + k < m {
            cums[p][j + k]
        } else {
            cums[p][m - 1]
        }) - cums[p][j]
    };
    let side_at = |f: &dyn Fn(usize) -> f64| Side {
        g: Some(f(0)),
        c: Some(f(1)),
        l: Some(f(2)),
        n: Some(f(3)),
    };
    let f_side = side_at(&|p| cums[p][k.min(m - 1)]);
    let l_side = side_at(&|p| cums[p][m - 1] - cums[p][m.saturating_sub(k + 1)]);
    let glob_side = side_at(&|p| glob[p]);
    let (inrun, irun) = step_runs(c, g, step);
    let gc = side_cols(glob_side, 1.0, step);
    let fc = side_cols(f_side, LOCAL_MIN_GAPS, step);
    let lc = side_cols(l_side, LOCAL_MIN_GAPS, step);
    let gi = gc.i.unwrap_or(stepf / fmax(1.0, typ));
    let gs = gc.slow;
    let none = Side {
        g: None,
        c: None,
        l: None,
        n: None,
    };
    let cut_slow = |x: Side, xc: &SideCols, edge_slow: bool, cut: bool| -> bool {
        if !cut {
            return xc.slow;
        }
        let one_more = match (x.g, x.c) {
            (Some(gg), Some(cc)) => Some(gt(gg / (cc + 1.0), SLOW_MARGIN * stepf)),
            _ => None,
        };
        let robust = (xc.slow && one_more.unwrap_or(false)) || edge_slow;
        xc.valid && robust
    };
    let off = |i: f64, x: f64| (i / x).ln().abs();
    let mut est = Est {
        interval: vec![0.0; m],
        sl: vec![false; m],
        it: vec![0.0; m],
        slt: vec![false; m],
        gi,
    };
    for j in 0..m {
        let p_side = if j > 0 {
            side_at(&|p| b_of(p, j - 1))
        } else {
            none
        };
        let a_side = side_at(&|p| a_of(p, j));
        let b_side = side_at(&|p| b_of(p, j));
        let pc = side_cols(p_side, LOCAL_MIN_GAPS, step);
        let ac = side_cols(a_side, LOCAL_MIN_GAPS, step);
        let bc = side_cols(b_side, LOCAL_MIN_GAPS, step);
        let ps = cut_slow(p_side, &pc, fc.slow, j <= k);
        let as_ = cut_slow(a_side, &ac, lc.slow, j + k > m - 1);
        let x = g[j].map(|gj| gj / c[j]);
        let after = !pc.valid
            || (ac.valid
                && match x {
                    None => true,
                    Some(x) => match (ac.i, pc.i) {
                        (Some(ai), Some(pi)) => lt(off(ai, x), off(pi, x)),
                        _ => false,
                    },
                });
        let run = inrun[j];
        est.interval[j] = if run {
            irun[j]
        } else {
            (if after { ac.i } else { pc.i }).unwrap_or(gi)
        };
        est.sl[j] = (if pc.valid || ac.valid { ps || as_ } else { gs }) && !run;
        est.it[j] = if run { irun[j] } else { bc.i.unwrap_or(gi) };
        est.slt[j] = (if bc.valid { bc.slow } else { gs }) && !run;
    }
    est
}

/// `_step_runs`: per non-zero bucket, whether its gap lies in a step-rate run, and the run's
/// interval.
fn step_runs(c: &[f64], g: &[Option<f64>], step: i64) -> (Vec<bool>, Vec<f64>) {
    let m = c.len();
    let stepf = step as f64;
    let x: Vec<Option<f64>> = (0..m).map(|j| g[j].map(|gj| gj / c[j])).collect();
    let near = |v: &[bool], j: usize, k: i64| -> bool {
        let t = j as i64 + k;
        t >= 0 && (t as usize) < m && v[t as usize]
    };
    let long: Vec<bool> = x
        .iter()
        .map(|x| x.is_some_and(|x| gt(x, stepf) && le(x, 2.0 * stepf)))
        .collect();
    let big: Vec<bool> = x
        .iter()
        .map(|x| x.is_none_or(|x| gt(x, 2.0 * stepf)))
        .collect();
    let first: Vec<bool> = x.iter().map(Option::is_none).collect();
    let cut: Vec<bool> = (0..m)
        .map(|j| big[j] || (long[j] && (near(&long, j, -1) || near(&long, j, 1))))
        .collect();
    let open: Vec<bool> = cut.iter().map(|c| !c).collect();
    let one: Vec<bool> = (0..m)
        .map(|j| !first[j] && near(&open, j, -1) && near(&open, j, 1))
        .collect();
    let two: Vec<bool> = (0..m)
        .map(|j| {
            long[j]
                && ((near(&long, j, 1) && near(&open, j, -1) && near(&open, j, 2))
                    || (near(&long, j, -1) && near(&open, j, 1) && near(&open, j, -2)))
        })
        .collect();
    let cut2: Vec<bool> = (0..m).map(|j| cut[j] && !two[j]).collect();
    let end: Vec<bool> = (0..m).map(|j| cut[j] && !(one[j] || two[j])).collect();
    let mut run = vec![0i32; m];
    let mut acc = 0;
    for j in 0..m {
        acc += end[j] as i32;
        run[j] = acc;
    }
    let gv = |j: usize| g[j].unwrap_or(f64::NAN);
    let part = |e: &dyn Fn(usize) -> f64, j: usize| if !cut2[j] { e(j) } else { 0.0 };
    // per-run sums
    let mut sums: HashMap<i32, (f64, f64, f64)> = HashMap::new();
    {
        let mut by: BTreeMap<i32, Vec<usize>> = BTreeMap::new();
        for (j, r) in run.iter().enumerate() {
            by.entry(*r).or_default().push(j);
        }
        for (r, rows) in by {
            let gs = kahan(rows.iter().map(|&j| part(&gv, j)));
            let cs = kahan(rows.iter().map(|&j| part(&|j| c[j], j)));
            let ns = kahan(rows.iter().map(|&j| part(&|_| 1.0, j)));
            sums.insert(r, (gs, cs, ns));
        }
    }
    let k = LOCAL_GAPS;
    let pg: Vec<f64> = (0..m).map(|j| part(&gv, j)).collect();
    let pc: Vec<f64> = (0..m).map(|j| part(&|j| c[j], j)).collect();
    let window = |v: &[f64], lo: usize, hi: usize| v[lo..=hi].iter().fold(0.0, |a, b| a + b);
    let rate_ok = |gg: f64, cc: f64| gt(cc, 1.0) && le(gg / cc, SLOW_MARGIN * stepf);
    let mut inrun = vec![false; m];
    let mut irun = vec![0.0; m];
    for j in 0..m {
        let (gs, cs, ns) = sums[&run[j]];
        let step_rate =
            ge(ns, LOCAL_MIN_GAPS) && gt(cs, 1.0) && le(gs / (cs - 1.0), SLOW_MARGIN * stepf);
        let lo = (j + 1).saturating_sub(k);
        let hi = (j + k - 1).min(m - 1);
        let local = rate_ok(window(&pg, lo, j), window(&pc, lo, j))
            || rate_ok(window(&pg, j, hi), window(&pc, j, hi));
        inrun[j] = !end[j] && step_rate && local;
        irun[j] = gs / cs;
    }
    (inrun, irun)
}

/// What `_cadence` keeps between its first part (before the spill pairing, which runs across
/// all series) and its second.
struct CadA {
    nz_idx: Vec<usize>,
    c: Vec<f64>,
    g: Vec<Option<f64>>,
    sl: Vec<bool>,
    gi: Vec<f64>,
    zero: Vec<bool>,
    refs: Vec<Option<i64>>,
    events: Vec<(usize, bool, bool, bool)>, // (row, _ev0, _evx, _ev00)
}

fn cadence(sers: &mut [Ser], step: i64, confirm: Option<&[Option<i64>]>, lattice_match: f64) {
    let stepf = step as f64;
    let cads: Vec<CadA> = sers.iter_mut().map(|s| cadence_a(s, step)).collect();
    // `_spilled`: one pass over every series' events in frame order
    let mut spill: Vec<HashSet<i64>> = vec![HashSet::new(); sers.len()];
    {
        let (mut cur, mut credit, mut pending, mut paired, mut fresh): (
            Option<usize>,
            bool,
            Option<i64>,
            bool,
            bool,
        ) = (None, false, None, false, true);
        let mut run_end: Option<i64> = None;
        let all = cads
            .iter()
            .enumerate()
            .flat_map(|(si, a)| {
                a.events
                    .iter()
                    .map(move |&(r, z, x, e)| (Some(si), r, z, x, e))
            })
            .chain(std::iter::once((None, 0, false, false, false)));
        for (sid, r, is_zero, reset, pair_end) in all {
            if sid != cur {
                if let (Some(p), true, Some(c)) = (pending, paired, cur) {
                    spill[c].insert(p);
                }
                (cur, credit, pending, paired, fresh) = (sid, false, None, false, true);
                if sid.is_none() {
                    break;
                }
            }
            let si = sid.unwrap_or(0);
            let t = sers[si].ts[r];
            if reset {
                if let (Some(p), true) = (pending, paired) {
                    spill[si].insert(p);
                }
                (credit, pending, fresh) = (false, None, true);
                run_end = if pair_end { Some(t) } else { None };
                continue;
            }
            if !is_zero {
                if let Some(p) = pending {
                    spill[si].insert(p);
                    (pending, paired) = (None, true);
                } else if fresh {
                    if let Some(re) = run_end
                        && t - re == step
                    {
                        spill[si].insert(re);
                    }
                    paired = true;
                } else {
                    credit = true;
                }
            } else if credit {
                spill[si].insert(t);
                (credit, paired) = (false, true);
            } else {
                pending = Some(t);
            }
            (fresh, run_end) = (false, None);
        }
    }
    for (si, (s, a)) in sers.iter_mut().zip(cads).enumerate() {
        let n = s.ts.len();
        let sp: Vec<bool> = (0..n).map(|i| spill[si].contains(&s.ts[i])).collect();
        for i in 0..n {
            s.missed[i] = if s.slow[i] {
                match a.refs[i] {
                    None => true,
                    Some(r) => {
                        let miss_after =
                            fmax(SLOW_MISS_RATIO * s.interval[i], s.interval[i] + stepf);
                        gt((s.ts[i] - r) as f64, miss_after)
                    }
                }
            } else {
                !sp[i]
            };
        }
        let skipped: Vec<bool> = (0..n).map(|i| a.zero[i] && !sp[i]).collect();
        let miss: Vec<bool> = (0..n)
            .map(|i| a.zero[i] && s.missed[i] && !s.slow[i])
            .collect();
        let cad = lattice(
            s,
            &a,
            &skipped,
            &miss,
            step,
            confirm.map(|c| c[si]),
            confirm.is_some(),
            lattice_match,
        );
        // `lost` (missed buckets per gap, taken out of the gap's time): Python groups the filtered
        // 0 buckets by `gap_of`, an expression evaluated on that filtered frame, where no row is a
        // non-zero bucket, so every key is null and dropped: `_lost` is always null (0) and `_g2`
        // is `_g`. Kept as Python computes it.
        let m = a.nz_idx.len();
        let g2: Vec<Option<f64>> = a.g.clone();
        let med = rolling_median_center(&g2, LOCAL_GAPS);
        let use_: Vec<bool> = (0..m)
            .map(|j| {
                matches!((g2[j], med[j]), (Some(v), Some(md)) if le(v, HOLE_RATIO * md)) && !a.sl[j]
            })
            .collect();
        let floor = if (0..n).any(|i| cad[i] && !s.undet[i]) {
            1.0 / SLOW_MARGIN
        } else {
            1.0
        };
        let fast = if m == 0 {
            None
        } else {
            let typ = median(a.c.clone()).unwrap_or(f64::NAN);
            let per_bucket = |u: &dyn Fn(usize) -> bool| -> f64 {
                let nn = kahan((0..m).filter(|&j| u(j)).map(|j| a.c[j]));
                let tt = kahan((0..m).filter(|&j| u(j)).map(|j| g2[j].unwrap_or(f64::NAN)));
                let v = if gt(tt, 0.0) { stepf * nn / tt } else { typ };
                clip_lower(v, floor)
            };
            let mut fast = per_bucket(&|j| use_[j]);
            for _ in 0..BASELINE_PASSES {
                let f = fast;
                fast = per_bucket(&|j| use_[j] && !short(a.c[j], f));
            }
            Some(fast)
        };
        for i in 0..n {
            s.expected[i] = if s.slow[i] {
                stepf / s.interval[i]
            } else {
                fast.unwrap_or(1.0)
            };
        }
    }
}

/// `_cadence` up to the spill events; sets `interval`, `slow` on the series.
fn cadence_a(s: &mut Ser, step: i64) -> CadA {
    let n = s.ts.len();
    let stepf = step as f64;
    let nz_b: Vec<bool> = (0..n).map(|i| gt(s.obs[i], 0.0) && !s.unk[i]).collect();
    let nz_idx: Vec<usize> = (0..n).filter(|&i| nz_b[i]).collect();
    let c: Vec<f64> = nz_idx.iter().map(|&i| s.obs[i]).collect();
    let g: Vec<Option<f64>> = (0..nz_idx.len())
        .map(|j| {
            if j == 0 {
                None
            } else {
                Some((s.ts[nz_idx[j]] - s.ts[nz_idx[j - 1]]) as f64)
            }
        })
        .collect();
    let est = if nz_idx.is_empty() {
        None
    } else {
        Some(local_interval(&c, &g, step))
    };
    // `_spread`
    let mut interval = vec![stepf; n];
    let mut slow = vec![false; n];
    let mut gi = vec![stepf; n];
    if let Some(e) = &est {
        let mut j_next = 0usize; // first nz index with row >= i
        for i in 0..n {
            while j_next < nz_idx.len() && nz_idx[j_next] < i {
                j_next += 1;
            }
            if j_next < nz_idx.len() {
                interval[i] = e.interval[j_next];
                slow[i] = e.sl[j_next];
            } else {
                let jl = nz_idx.len() - 1;
                interval[i] = e.it[jl];
                slow[i] = e.slt[jl];
            }
            gi[i] = e.gi;
        }
    }
    s.interval = interval;
    s.slow = slow;
    let alive: Vec<bool> = (0..n).map(|i| s.alive(i)).collect();
    let mut refs = vec![None; n];
    let mut last: Option<i64> = None;
    for i in 0..n {
        if nz_b[i] || s.unk[i] {
            last = Some(s.ts[i]);
        }
        refs[i] = last;
    }
    let zero: Vec<bool> = (0..n)
        .map(|i| s.obs[i] == 0.0 && !s.unk[i] && alive[i])
        .collect();
    let near_one: Vec<bool> = (0..n)
        .map(|i| {
            let rate = stepf / s.interval[i];
            !s.slow[i] && ge(rate, SPILL_RATE.0) && le(rate, SPILL_RATE.1)
        })
        .collect();
    let lone: Vec<bool> = (0..n)
        .map(|i| (i > 0 && nz_b[i - 1]) && (i + 1 >= n || nz_b[i + 1]))
        .collect();
    let ev0: Vec<bool> = (0..n).map(|i| zero[i] && lone[i] && near_one[i]).collect();
    let ev2: Vec<bool> = (0..n)
        .map(|i| nz_b[i] && ge(s.obs[i], 2.0) && near_one[i])
        .collect();
    let evx: Vec<bool> = (0..n).map(|i| (zero[i] && !lone[i]) || s.unk[i]).collect();
    let run0: Vec<bool> = (0..n).map(|i| evx[i] && !s.unk[i]).collect();
    let at = |e: &[bool], i: usize, k: i64| -> bool {
        let t = i as i64 - k;
        t >= 0 && (t as usize) < n && e[t as usize]
    };
    let ev00: Vec<bool> = (0..n)
        .map(|i| run0[i] && at(&run0, i, 1) && !at(&evx, i, 2) && !at(&evx, i, -1) && near_one[i])
        .collect();
    let events = (0..n)
        .filter(|&i| ev0[i] || ev2[i] || evx[i])
        .map(|i| (i, ev0[i], evx[i], ev00[i]))
        .collect();
    let sl = est.as_ref().map(|e| e.sl.clone()).unwrap_or_default();
    CadA {
        nz_idx,
        c,
        g,
        sl,
        gi,
        zero,
        refs,
        events,
    }
}

/// `_lattice`: sets `undet` and updates `missed` on the series; returns `_cad` per row.
#[allow(clippy::too_many_arguments)]
fn lattice(
    s: &mut Ser,
    a: &CadA,
    skipped: &[bool],
    miss: &[bool],
    step: i64,
    confirm: Option<Option<i64>>,
    has_confirm: bool,
    lattice_match: f64,
) -> Vec<bool> {
    let n = s.ts.len();
    let stepf = step as f64;
    let w = LATTICE_SPACINGS;
    let twos = (0..n).filter(|&i| ge(s.obs[i], 2.0) && !s.unk[i]).count() as u32;
    let zi: Vec<usize> = (0..n).filter(|&i| skipped[i]).collect();
    let nzr = zi.len();
    let mut cad = vec![false; n];
    if nzr == 0 {
        return cad;
    }
    let d: Vec<Option<f64>> = (0..nzr)
        .map(|q| {
            if q == 0 {
                None
            } else {
                Some((s.ts[zi[q]] - s.ts[zi[q - 1]]) as f64 / stepf)
            }
        })
        .collect();
    let regular = |lo: f64, hi: f64| {
        ge(lo, LATTICE_MIN) && le(hi - lo, fmax(LATTICE_SLACK, LATTICE_SPREAD * lo))
    };
    let wv: Vec<bool> = (0..nzr)
        .map(|q| {
            if q + 1 < w || d[q + 1 - w..=q].iter().any(Option::is_none) {
                return false;
            }
            let win: Vec<f64> = d[q + 1 - w..=q].iter().flatten().copied().collect();
            let lo = win.iter().copied().reduce(f64::min).unwrap_or(f64::NAN);
            let hi = win.iter().copied().reduce(f64::max).unwrap_or(f64::NAN);
            regular(lo, hi)
        })
        .collect();
    let dv: Vec<f64> = d.iter().flatten().copied().collect();
    let steady = match (
        quantile_nearest(dv.clone(), 0.25),
        quantile_nearest(dv.clone(), 0.75),
    ) {
        (Some(q1), Some(q3)) => regular(q1, q3) && dv.len() >= w && 2 * twos as u64 <= nzr as u64,
        _ => false,
    };
    let dmed = median(dv);
    let span = (s.ts[zi[nzr - 1]] - s.ts[zi[0]]) as f64 / stepf;
    let mm = span / ((nzr as u32).wrapping_sub(1)) as f64;
    let interval = stepf * mm / (mm - 1.0);
    let u = if !has_confirm {
        true
    } else {
        match confirm.flatten() {
            None => true,
            Some(cf) => !(cf > step && le((interval / cf as f64 - 1.0).abs(), lattice_match)),
        }
    };
    let gok_of = |i: usize| le(a.gi[i], SLOW_MARGIN * stepf);
    let mut off = vec![false; n];
    for q in 0..nzr {
        let i = zi[q];
        if !(steady || gok_of(i)) {
            continue;
        }
        let has_prev = d[q].is_some();
        let has_next = q + 1 < nzr;
        let covered = (0..=w)
            .any(|k| (q + k < nzr && wv[q + k]) && (k >= 1 || !has_next) && (k < w || !has_prev));
        cad[i] = covered && miss[i] && steady;
        let nxt = if q + 1 < nzr { d[q + 1] } else { None };
        let mn = match (d[q], nxt) {
            (Some(x), Some(y)) => Some(fmin(x, y)),
            (Some(x), None) | (None, Some(x)) => Some(x),
            (None, None) => None,
        };
        off[i] = matches!((mn, dmed), (Some(mn), Some(md)) if le(mn, md / 2.0));
        s.undet[i] = cad[i] && u;
    }
    for i in 0..n {
        s.missed[i] = (s.missed[i] && !cad[i]) || off[i];
    }
    cad
}

/// `_interval_change`: a count rate change between the halves of the non-zero buckets.
fn interval_change(s: &mut Ser, by_gap: bool) {
    if by_gap {
        return;
    }
    let idx: Vec<usize> = (0..s.ts.len()).filter(|&i| gt(s.obs[i], 0.0)).collect();
    let m = idx.len();
    let half = m / 2;
    let (early, late) = (&idx[..half], &idx[half..]);
    if early.is_empty() || late.is_empty() {
        return;
    }
    let vals = |rows: &[usize]| rows.iter().map(|&i| s.obs[i]).collect::<Vec<f64>>();
    let (ve, vl) = (vals(early), vals(late));
    let mean = |v: &[f64]| kahan(v.iter().copied()) / v.len() as f64;
    let (m_e, m_l) = (
        median(ve.clone()).unwrap_or(f64::NAN),
        median(vl.clone()).unwrap_or(f64::NAN),
    );
    let (mean_e, mean_l) = (mean(&ve), mean(&vl));
    let q = |v: &[f64], p: f64| quantile_nearest(v.to_vec(), p).unwrap_or(f64::NAN);
    let exp = clip_lower(median(vals(&idx)).unwrap_or(f64::NAN), 1.0);
    let lo = fmin(mean_e, mean_l);
    let hi = fmax(mean_e, mean_l);
    let separated = if ge(mean_l, mean_e) {
        gt(q(&vl, 0.25), q(&ve, 0.75))
    } else {
        gt(q(&ve, 0.25), q(&vl, 0.75))
    };
    let dist = |x: f64| (x / exp).ln().abs();
    let late_is_odd = ge(dist(m_l), dist(m_e));
    if !(early.len() >= CHANGE_MIN_BUCKETS
        && late.len() >= CHANGE_MIN_BUCKETS
        && ge(hi, CHANGE_RATIO * lo)
        && separated)
    {
        return;
    }
    let rows = if late_is_odd { late } else { early };
    let (a, b) = (s.ts[rows[0]], s.ts[rows[rows.len() - 1]]);
    for i in 0..s.ts.len() {
        if s.ts[i] >= a && s.ts[i] <= b {
            s.flags[i] |= Flag::INTERVAL_CHANGE;
        }
    }
}

/// `_gap_interval_change`: rate changes in series with a slower-than-step stretch, from the local
/// time per sample.
fn gap_interval_change(s: &mut Ser, by_gap: bool) {
    if !by_gap {
        return;
    }
    let n = s.ts.len();
    let pos: Vec<usize> = (0..n).filter(|&i| gt(s.obs[i], 0.0)).collect();
    // rows with a gap (all but the first non-zero bucket)
    let rows: Vec<(usize, f64, f64)> = (1..pos.len())
        .map(|j| {
            let gx = (s.ts[pos[j]] - s.ts[pos[j - 1]]) as f64;
            (pos[j], gx, gx / s.obs[pos[j]])
        })
        .collect();
    if rows.is_empty() {
        return;
    }
    let p = rows.len();
    let gs: Vec<Option<f64>> = rows.iter().map(|r| Some(r.1)).collect();
    let med = rolling_median_center(&gs, LOCAL_GAPS);
    let kept: Vec<bool> = (0..p)
        .map(|j| med[j].is_some_and(|md| le(rows[j].1, HOLE_RATIO * md)))
        .collect();
    let h = CHANGE_WINDOW / 2;
    let roll = |e: &dyn Fn(usize) -> f64, j: usize| {
        let lo = j.saturating_sub(h);
        let hi = (j + h).min(p - 1);
        (lo..=hi)
            .map(|t| if kept[t] { e(t) } else { 0.0 })
            .fold(0.0, |a, b| a + b)
    };
    // (row, gx, x, mx), finite mx only
    let f: Vec<(usize, f64, f64, f64)> = (0..p)
        .map(|j| {
            (
                rows[j].0,
                rows[j].1,
                rows[j].2,
                roll(&|t| rows[t].1, j) / roll(&|t| s.obs[rows[t].0], j),
            )
        })
        .filter(|r| r.3.is_finite())
        .collect();
    if f.is_empty() {
        return;
    }
    let mn = f.iter().map(|r| r.3).fold(f64::INFINITY, f64::min);
    let mx = f.iter().map(|r| r.3).fold(f64::NEG_INFINITY, f64::max);
    let mid = (mn * mx).sqrt();
    let slower: Vec<bool> = f.iter().map(|r| ge(r.3, mid)).collect();
    let pick = |want: bool| {
        f.iter()
            .zip(&slower)
            .filter(move |(_, s)| **s == want)
            .map(|(r, _)| *r)
    };
    let ratio = mx / mn;
    let n_slow = pick(true).count();
    let n_fast = pick(false).count();
    let q1_slow = quantile_nearest(pick(true).map(|r| r.2).collect(), 0.25);
    let q3_fast = quantile_nearest(pick(false).map(|r| r.2).collect(), 0.75);
    let t_slow = kahan(pick(true).map(|r| r.1));
    let t_fast = kahan(pick(false).map(|r| r.1));
    let hit = ge(ratio, CHANGE_RATIO)
        && n_slow >= CHANGE_MIN_BUCKETS
        && n_fast >= CHANGE_MIN_BUCKETS
        && matches!((q1_slow, q3_fast), (Some(a), Some(b)) if gt(a, b));
    let odd_slow = le(t_slow, t_fast);
    let mut gchg: Vec<Option<bool>> = vec![None; n];
    for (r, sl) in f.iter().zip(&slower) {
        gchg[r.0] = Some(hit && *sl == odd_slow);
    }
    // backward fill, then forward fill
    let mut filled = vec![None; n];
    let mut next = None;
    for i in (0..n).rev() {
        if gchg[i].is_some() {
            next = gchg[i];
        }
        filled[i] = next;
    }
    let mut prev = None;
    for i in 0..n {
        if gchg[i].is_some() {
            prev = gchg[i];
        }
        if filled[i].is_none() {
            filled[i] = prev;
        }
    }
    for i in 0..n {
        if filled[i].unwrap_or(false) && s.alive(i) {
            s.flags[i] |= Flag::INTERVAL_CHANGE;
        }
    }
}

// ---- coarsen / merge ------------------------------------------------------------------------

fn is_cadence(r: &StateRow) -> bool {
    r.state == UNKNOWN && r.flags & Flag::CADENCE != 0
}

fn classify(
    any_alive: bool,
    any_unknown: bool,
    nothing_seen: bool,
    any_gap: bool,
    any_suspect: bool,
) -> u8 {
    if !any_alive {
        ABSENT
    } else if any_unknown {
        UNKNOWN
    } else if nothing_seen && any_suspect {
        SUSPECT
    } else if nothing_seen {
        EMPTY
    } else if any_gap {
        PARTIAL
    } else {
        OK
    }
}

/// Merge buckets into coarser ones ending at multiples of `new_step_ms`; sorted by series, ts.
pub fn coarsen(states: &[StateRow], new_step_ms: i64) -> Vec<StateRow> {
    if states.is_empty() {
        return Vec::new();
    }
    let k = new_step_ms;
    let mut groups: BTreeMap<(&str, i64), Vec<&StateRow>> = BTreeMap::new();
    for r in states {
        groups
            .entry((r.series_id.as_str(), (r.ts_ms + k - 1).div_euclid(k) * k))
            .or_default()
            .push(r);
    }
    groups
        .into_iter()
        .map(|((sid, ts), rows)| {
            let alive = |r: &&&StateRow| r.state != ABSENT;
            let any = |f: &dyn Fn(&StateRow) -> bool| rows.iter().any(|r| f(r));
            let cadence = any(&is_cadence);
            let seen = any(&|r| r.state == OK || r.state == PARTIAL);
            StateRow {
                ts_ms: ts,
                series_id: sid.to_string(),
                observed: kahan(rows.iter().filter(alive).map(|r| r.observed)),
                expected: kahan(rows.iter().filter(alive).map(|r| r.expected)),
                state: classify(
                    any(&|r| r.state != ABSENT),
                    any(&|r| r.state == UNKNOWN && !is_cadence(r)) || (cadence && !seen),
                    !seen,
                    any(&|r| matches!(r.state, PARTIAL | EMPTY | SUSPECT) || is_cadence(r)),
                    any(&|r| r.state == SUSPECT),
                ),
                flags: rows.iter().fold(0, |a, r| a | r.flags),
            }
        })
        .collect()
}

/// Combine member series per bucket (spec §5.2); series `group_of` lacks are left out. Sorted by
/// group, ts.
pub fn merge(states: &[StateRow], group_of: &HashMap<String, String>) -> Vec<GroupRow> {
    let mut groups: BTreeMap<(&str, i64), Vec<&StateRow>> = BTreeMap::new();
    for r in states {
        if let Some(g) = group_of.get(&r.series_id) {
            groups.entry((g.as_str(), r.ts_ms)).or_default().push(r);
        }
    }
    groups
        .into_iter()
        .map(|((group, ts), rows)| {
            let alive_rows = || rows.iter().filter(|r| r.state != ABSENT);
            let alive = alive_rows().count() as i32;
            let reporting = rows
                .iter()
                .filter(|r| r.state == OK || r.state == PARTIAL)
                .count() as i32;
            let cadence = rows.iter().any(|r| is_cadence(r));
            let mut silent: Vec<String> = rows
                .iter()
                .filter(|r| r.state == EMPTY)
                .map(|r| r.series_id.clone())
                .collect();
            silent.sort();
            GroupRow {
                ts_ms: ts,
                group: group.to_string(),
                alive,
                reporting,
                observed: kahan(alive_rows().map(|r| r.observed)),
                expected: kahan(alive_rows().map(|r| r.expected)),
                state: classify(
                    alive > 0,
                    rows.iter().any(|r| r.state == UNKNOWN && !is_cadence(r))
                        || (cadence && reporting == 0),
                    reporting == 0,
                    reporting < alive,
                    rows.iter().any(|r| r.state == SUSPECT),
                ),
                flags: rows.iter().fold(0, |a, r| a | r.flags),
                silent,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_match_polars() {
        assert_eq!(grid(60_001, 180_000, 60_000), vec![120_000, 180_000]);
        assert_eq!(quantile_nearest(vec![0.0, 1.0, 2.0], 0.25), Some(1.0));
        assert_eq!(
            quantile_nearest((0..7).map(f64::from).collect(), 0.75),
            Some(5.0)
        );
        assert_eq!(median(vec![1.0, f64::NAN, 0.0]), Some(1.0));
        assert_eq!(count_times(2000, 3_600_000), 2_905_032_704.0);
        assert!(lt(1.0, f64::NAN) && !lt(f64::NAN, 1.0));
        assert_eq!(merge_spans(&[]), vec![]);
    }
}
