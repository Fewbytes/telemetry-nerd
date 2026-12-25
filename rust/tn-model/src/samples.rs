//! T1 sample statistics (port of `analysis/samples.py`): what a short window of raw values says
//! about a metric's behaviour. A counter never decreases except by resetting toward zero, so a
//! decrease that keeps at least half the value ("small decrease") is evidence of a gauge, and a
//! metric that only ever grows is evidence of a counter. A short window can only suggest.

use serde_json::{Value, json};

/// a decrease below this fraction of the previous value is a counter reset
pub const RESET_FRACTION: f64 = 0.5;
/// a series with fewer samples does not vote
pub const MIN_SERIES_SAMPLES: i64 = 10;
pub const COUNTER_MIN_INCREASES: i64 = 5;
pub const NONNEG_MIN_SAMPLES: i64 = 30;
/// fewer pooled samples than this say nothing about a metric's range
pub const RANGE_MIN_SAMPLES: usize = 30;
pub const RANGE_QUANTILES: (f64, f64) = (0.01, 0.99);

#[derive(Clone, Debug, PartialEq)]
pub struct SeriesStats {
    pub n: i64,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub negatives: i64,
    pub increases: i64,
    pub decreases: i64,
    pub resets: i64,
    pub small_decreases: i64,
    pub integral: bool,
    pub constant: bool,
}

fn finite(values: impl IntoIterator<Item = Option<f64>>) -> Vec<f64> {
    values.into_iter().flatten().filter(|x| x.is_finite()).collect()
}

/// `scan_series`: None and non-finite values are dropped first.
pub fn scan_series(values: impl IntoIterator<Item = Option<f64>>) -> SeriesStats {
    let v = finite(values);
    if v.is_empty() {
        return SeriesStats {
            n: 0,
            min: None,
            max: None,
            negatives: 0,
            increases: 0,
            decreases: 0,
            resets: 0,
            small_decreases: 0,
            integral: false,
            constant: false,
        };
    }
    let (mut increases, mut decreases, mut resets, mut small) = (0, 0, 0, 0);
    for w in v.windows(2) {
        let (prev, cur) = (w[0], w[1]);
        let d = cur - prev;
        if d > 0.0 {
            increases += 1;
        }
        if d < 0.0 {
            decreases += 1;
            if cur < prev * RESET_FRACTION {
                resets += 1;
            } else {
                small += 1;
            }
        }
    }
    // numpy's min/max propagate nothing here (all finite): plain folds
    let min = v.iter().copied().fold(v[0], |a, b| if b < a { b } else { a });
    let max = v.iter().copied().fold(v[0], |a, b| if b > a { b } else { a });
    SeriesStats {
        n: v.len() as i64,
        min: Some(min),
        max: Some(max),
        negatives: v.iter().filter(|x| **x < 0.0).count() as i64,
        increases,
        decreases,
        resets,
        small_decreases: small,
        integral: v.iter().all(|x| *x == x.round_ties_even()),
        constant: v.len() > 1 && v.iter().all(|x| *x == v[0]),
    }
}

/// Pooled over a metric's series.
#[derive(Clone, Debug, PartialEq)]
pub struct SampleStats {
    pub series: i64,
    /// series with enough samples to judge
    pub voting: i64,
    pub n: i64,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub negatives: i64,
    pub increases: i64,
    pub decreases: i64,
    pub resets: i64,
    pub small_decreases: i64,
    /// voting series with at least one small decrease
    pub gauge_voters: i64,
    pub integral: bool,
    /// every series constant
    pub constant: bool,
}

impl SampleStats {
    pub fn counter_like(&self) -> bool {
        self.voting > 0 && self.increases >= COUNTER_MIN_INCREASES && self.small_decreases == 0 && self.negatives == 0
    }

    pub fn gauge_like(&self) -> bool {
        self.voting > 0 && self.gauge_voters * 2 >= self.voting
    }

    pub fn grows_only(&self) -> bool {
        self.increases >= COUNTER_MIN_INCREASES && self.decreases == 0
    }

    pub fn nonnegative(&self) -> bool {
        self.n >= NONNEG_MIN_SAMPLES && self.negatives == 0
    }

    pub fn verdict(&self) -> &'static str {
        if self.n == 0 {
            "no data"
        } else if self.constant {
            "constant"
        } else if self.gauge_like() {
            "gauge-like"
        } else if self.counter_like() {
            "counter-like"
        } else {
            "inconclusive"
        }
    }
}

/// Python's `min(list)` / `max(list)`: the first of equal values wins.
fn py_min(xs: impl Iterator<Item = f64>) -> Option<f64> {
    xs.fold(None, |a: Option<f64>, b| match a {
        Some(x) if b >= x => Some(x),
        _ => Some(b),
    })
}

fn py_max(xs: impl Iterator<Item = f64>) -> Option<f64> {
    xs.fold(None, |a: Option<f64>, b| match a {
        Some(x) if b <= x => Some(x),
        _ => Some(b),
    })
}

pub fn pool(stats: &[SeriesStats]) -> SampleStats {
    let ss: Vec<&SeriesStats> = stats.iter().filter(|s| s.n > 0).collect();
    let voting: Vec<&&SeriesStats> = ss.iter().filter(|s| s.n >= MIN_SERIES_SAMPLES).collect();
    let sum = |f: fn(&SeriesStats) -> i64| ss.iter().map(|s| f(s)).sum::<i64>();
    SampleStats {
        series: ss.len() as i64,
        voting: voting.len() as i64,
        n: sum(|s| s.n),
        min: py_min(ss.iter().filter_map(|s| s.min)),
        max: py_max(ss.iter().filter_map(|s| s.max)),
        negatives: sum(|s| s.negatives),
        increases: sum(|s| s.increases),
        decreases: sum(|s| s.decreases),
        resets: sum(|s| s.resets),
        small_decreases: sum(|s| s.small_decreases),
        gauge_voters: voting.iter().filter(|s| s.small_decreases > 0).count() as i64,
        integral: !ss.is_empty() && ss.iter().all(|s| s.integral),
        constant: !ss.is_empty() && ss.iter().all(|s| s.constant),
    }
}

/// What a metric's values look like over a short window (telemetry-nerd-4f1): observed, not
/// physical. p1-p99 with min/max beside it; each end carries a distribution-free 95% interval
/// from order statistics (independent samples assumed: a lower bound under autocorrelation).
#[derive(Clone, Debug, PartialEq)]
pub struct CharacteristicRange {
    pub lo: f64,
    pub hi: f64,
    pub median: f64,
    pub min: f64,
    pub max: f64,
    pub n: i64,
    pub lo_ci: (f64, f64),
    pub hi_ci: (f64, f64),
}

impl CharacteristicRange {
    pub fn claim_value(&self, window: &str, series: i64) -> Value {
        json!({
            "lo": self.lo, "hi": self.hi, "median": self.median, "min": self.min,
            "max": self.max, "q": [RANGE_QUANTILES.0, RANGE_QUANTILES.1], "n": self.n, "series": series,
            "window": window, "lo_ci95": [self.lo_ci.0, self.lo_ci.1], "hi_ci95": [self.hi_ci.0, self.hi_ci.1],
            "interval": "order statistics, independent samples assumed: a lower bound under autocorrelation",
        })
    }
}

/// `np.quantile(sorted, q)` (method "linear") of an ascending, non-empty, finite array.
pub fn np_quantile_sorted(v: &[f64], q: f64) -> f64 {
    let n = v.len();
    let vi = (n as f64 - 1.0) * q;
    if vi >= n as f64 - 1.0 {
        return v[n - 1];
    }
    if vi < 0.0 {
        return v[0];
    }
    let prev = vi.floor();
    let gamma = vi - prev;
    let (a, b) = (v[prev as usize], v[prev as usize + 1]);
    let diff = b - a;
    // numpy's _lerp: b - diff * (1 - t) where t >= 0.5
    if gamma >= 0.5 {
        b - diff * (1.0 - gamma)
    } else {
        a + diff * gamma
    }
}

fn order_ci(v: &[f64], p: f64) -> (f64, f64) {
    let n = v.len() as f64;
    let half = 1.96 * (n * p * (1.0 - p)).sqrt();
    let lo_rank = ((n * p - half).floor() as i64 - 1).max(0) as usize;
    let hi_rank = ((n * p + half).ceil() as i64 - 1).min(v.len() as i64 - 1) as usize;
    (v[lo_rank], v[hi_rank])
}

/// Robust range of pooled samples (every series, every step); None below RANGE_MIN_SAMPLES.
pub fn characteristic_range(values: impl IntoIterator<Item = Option<f64>>) -> Option<CharacteristicRange> {
    let mut v = finite(values);
    if v.len() < RANGE_MIN_SAMPLES {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let (qlo, qhi) = RANGE_QUANTILES;
    Some(CharacteristicRange {
        lo: np_quantile_sorted(&v, qlo),
        hi: np_quantile_sorted(&v, qhi),
        median: np_quantile_sorted(&v, 0.5),
        min: v[0],
        max: v[v.len() - 1],
        n: v.len() as i64,
        lo_ci: order_ci(&v, qlo),
        hi_ci: order_ci(&v, qhi),
    })
}
