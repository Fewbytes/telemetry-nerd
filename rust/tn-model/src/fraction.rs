//! Fraction of observations above a threshold, from histogram bucket counts (port of
//! `analysis/fraction.py`, spec §5.1). Exact at a source bucket edge, otherwise bounded by the
//! bucket containing the threshold; never interpolated.

use crate::pytext::py_sum;

pub const Z95: f64 = 1.959964;

/// Python `max(a, b)` / `min(a, b)`: the first argument unless the second compares beyond it.
fn py_max(a: f64, b: f64) -> f64 {
    if b > a { b } else { a }
}

fn py_min(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}

/// Wilson score interval for a proportion (successes may be fractional: increase()).
pub fn wilson(successes: f64, n: f64, z: f64) -> (f64, f64) {
    if n <= 0.0 {
        return (0.0, 1.0);
    }
    let p = py_min(1.0, py_max(0.0, successes / n));
    let denom = 1.0 + z * z / n;
    let centre = (p + z * z / (2.0 * n)) / denom;
    let half = z * (p * (1.0 - p) / n + z * z / (4.0 * n * n)).sqrt() / denom;
    (py_max(0.0, centre - half), py_min(1.0, centre + half))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Over {
    pub n: f64,
    /// count in buckets entirely above x
    pub above: f64,
    /// count in the bucket containing x (0 when x is a source edge)
    pub inside: f64,
    /// the containing bucket when inexact
    pub bucket: Option<(f64, f64)>,
}

impl Over {
    pub fn exact(&self) -> bool {
        self.inside == 0.0
    }

    pub fn lo(&self) -> f64 {
        self.above / self.n
    }

    pub fn hi(&self) -> f64 {
        (self.above + self.inside) / self.n
    }
}

pub fn fraction_over(los: &[f64], his: &[f64], counts: &[f64], x: f64) -> Option<Over> {
    let n = py_sum(counts.iter().copied());
    if n <= 0.0 {
        return None;
    }
    let (mut above, mut inside) = (0.0, 0.0);
    let mut bucket = None;
    for ((&lo, &hi), &c) in los.iter().zip(his).zip(counts) {
        if c <= 0.0 {
            continue;
        }
        if lo >= x {
            above += c;
        } else if x < hi {
            inside += c;
            bucket = Some((lo, hi));
        }
    }
    Some(Over {
        n,
        above,
        inside,
        bucket,
    })
}

/// The comparison `fraction_over` answers on a scheme: ">=" on [lo, hi) buckets, else ">".
pub fn comparison(lower_inclusive: bool) -> &'static str {
    if lower_inclusive { ">=" } else { ">" }
}
