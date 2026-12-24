//! The verdict episode stage's count null (telemetry-nerd, 69ix.8): the CUSUM threshold h as
//! the (1 - alpha) quantile of the largest excursion over simulated in-control windows.
//!
//! A port of `CountNull.draw` + `_null_h` in `src/telemetry_nerd/analysis/verdicts.py`; the
//! Python docstrings state the model. Per simulated window (one row of blocks):
//!
//! 1. counts: negative-binomial at mean m and variance d x m (a gamma-mixed Poisson: rate
//!    ~ Gamma(m / (d - 1), d - 1)), Poisson at d = 1; capped at the trials (binomial);
//! 2. centred on the window's own median share, standardised at the typical dispersion;
//! 3. episode_stage's transforms: recurring-step centring, prewhitening, the reference scale
//!    s, the window's own spread when wider, the sigma scenario r;
//! 4. the two-sided CUSUM's largest value (a NaN block drains each side by k).
//!
//! h is an order statistic of the peaks with a 90% one-sided margin for the simulation's own
//! noise. The RNG stream is not numpy's PCG64: h differs from the Python path within the
//! simulation's noise. Each window draws from its own xoshiro256++ stream (seeded from `seed`
//! and the window index), so h does not depend on the number of threads.
//!
//! How it is fast (69ix.17):
//!
//! - **Counts from tables.** A block's mean is the same in every window, so its count
//!   distribution is tabulated once per call (`pmf_table`: the exact negative-binomial or
//!   Poisson pmf, tails below 1e-17 of the mode dropped) as a Walker/Vose alias table; a draw
//!   is one 64-bit uniform, one table entry and a compare. A distribution too wide for a table
//!   (`TABLE_MAX`) takes the gamma-Poisson draw (numpy's Poisson algorithms: multiplication,
//!   Hörmann's PTRS, switching at lambda 20 where numpy switches at 10).
//! - **Batches of windows.** `L` windows run side by side (structure of arrays: one `[f64; L]`
//!   per block), so every stage vectorises across windows, the RNG steps included.
//! - **Median networks.** Every median is a sorting network pruned to the two middle
//!   positions (`MedianNet`): branch-free min/max across the batch's lanes, in f32 (a
//!   median's relative error ~6e-8, far below the simulation's noise). Blocks without a value
//!   (NaN) are the same in every window, so each stage's valid blocks are known up front
//!   (`Plan`).
//! - **One scale factor.** The reference scale, now's own spread and the sigma scenario fold
//!   into one multiplier in the CUSUM; divisions become reciprocals.
//! - AVX2 when the CPU has it (runtime detection; the same arithmetic, so the same h).

use rand::{RngExt, TryRng};
use rand_distr::{Distribution, Gamma};
use rayon::prelude::*;
use std::convert::Infallible;

/// xoshiro256++ (Blackman and Vigna), seeded as `rand_xoshiro::Xoshiro256PlusPlus::
/// seed_from_u64` (SplitMix64): the same stream, and a state the batched kernel can hold one
/// lane per window (`Lanes`).
#[derive(Clone, Debug)]
pub struct Rng([u64; 4]);

impl Rng {
    pub fn seed_from_u64(seed: u64) -> Rng {
        let mut x = seed;
        Rng(std::array::from_fn(|_| {
            x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let z = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }))
    }

    #[inline(always)]
    pub fn step(&mut self) -> u64 {
        let s = &mut self.0;
        let out = s[0].wrapping_add(s[3]).rotate_left(23).wrapping_add(s[0]);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        out
    }
}

impl TryRng for Rng {
    type Error = Infallible;

    #[inline]
    fn try_next_u32(&mut self) -> Result<u32, Infallible> {
        Ok((self.step() >> 32) as u32)
    }

    #[inline]
    fn try_next_u64(&mut self) -> Result<u64, Infallible> {
        Ok(self.step())
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Infallible> {
        for c in dst.chunks_mut(8) {
            let v = self.step().to_le_bytes();
            c.copy_from_slice(&v[..c.len()]);
        }
        Ok(())
    }
}

/// Everything h depends on (the Python `_count_null_h` cache key).
#[derive(Clone, Debug)]
pub struct NullSpec {
    /// expected events per block (0 where now has no block)
    pub m: Vec<f64>,
    /// exposure (trials) per block (0 where now has no block)
    pub nb: Vec<f64>,
    /// now's blocks
    pub ok: Vec<bool>,
    /// the cautious dispersion (variance / mean of a block count)
    pub d: f64,
    /// the typical dispersion the residuals are standardised at
    pub disp: f64,
    pub binomial: bool,
    pub sims: usize,
    /// a folded recurring step's phase: each side centred on its own median
    pub at: Option<usize>,
    /// prewhitened at `phi`
    pub pre: bool,
    pub phi: f64,
    /// the reference scale
    pub s: f64,
    /// the sigma scenario
    pub r: f64,
    pub alpha: f64,
    pub seed: u64,
    pub mad_scale: f64,
    pub k: f64,
}

/// Median of a non-empty slice (reordered): the mean of the two middle values, as numpy's.
pub fn median(v: &mut [f64]) -> f64 {
    let n = v.len();
    let hi = n / 2;
    let (left, m, _) = v.select_nth_unstable_by(hi, f64::total_cmp);
    let b = *m;
    if n % 2 == 1 {
        return b;
    }
    let a = left.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    (a + b) / 2.0
}

#[cfg(test)]
/// Median over the non-NaN values of `x`, NaN when none is; `buf` is scratch space.
fn nan_median(x: &[f64], buf: &mut Vec<f64>) -> f64 {
    buf.clear();
    buf.extend(x.iter().copied().filter(|v| !v.is_nan()));
    if buf.is_empty() {
        f64::NAN
    } else {
        median(buf)
    }
}

/// The largest two-sided CUSUM value over `w`, a NaN block contributing 0 (`_cusum_peaks`).
pub fn cusum_peak(w: &[f64], k: f64) -> f64 {
    let (mut hi, mut lo, mut top) = (0.0f64, 0.0f64, 0.0f64);
    for &x in w {
        let v = if x.is_nan() { 0.0 } else { x };
        hi = (hi + v - k).max(0.0);
        lo = (lo - v - k).max(0.0);
        top = top.max(hi).max(lo);
    }
    top
}

/// log Gamma(x) for x >= 1 (numpy's `random_loggam`: Stirling's series after a shift to 7).
fn loggam(x: f64) -> f64 {
    #[allow(clippy::excessive_precision)] // numpy's coefficients, as written there
    const A: [f64; 10] = [
        8.333333333333333e-02,
        -2.777777777777778e-03,
        7.936507936507937e-04,
        -5.952380952380952e-04,
        8.417508417508418e-04,
        -1.917526917526918e-03,
        6.410256410256410e-03,
        -2.955065359477124e-02,
        1.796443723688307e-01,
        -1.39243221690590e+00,
    ];
    if x == 1.0 || x == 2.0 {
        return 0.0;
    }
    let n = if x < 7.0 { (7.0 - x) as i64 } else { 0 };
    let mut x0 = x + n as f64;
    let x2 = (1.0 / x0) * (1.0 / x0);
    let gl0 = A.iter().rev().fold(0.0, |acc, &a| acc * x2 + a);
    let mut gl = gl0 / x0 + 0.5 * 1.837_877_066_409_345_3 + (x0 - 0.5) * x0.ln() - x0;
    for _ in 0..n {
        gl -= (x0 - 1.0).ln();
        x0 -= 1.0;
    }
    gl
}

const MULT_MAX: f64 = 20.0;

/// A Poisson deviate (numpy's two algorithms, `random_poisson`): 0 at lambda <= 0 (or NaN).
pub fn poisson(lambda: f64, rng: &mut Rng) -> f64 {
    if lambda.is_nan() || lambda <= 0.0 {
        return 0.0;
    }
    // multiplication costs ~lambda uniforms, PTRS a few logarithms: on x86-64 they cross near
    // 20 (numpy switches at 10)
    if lambda < MULT_MAX {
        let enlam = (-lambda).exp();
        let (mut x, mut prod) = (0.0, 1.0);
        loop {
            prod *= rng.random::<f64>();
            if prod > enlam {
                x += 1.0;
            } else {
                return x;
            }
        }
    }
    // PTRS: W. Hörmann, The transformed rejection method for generating Poisson random
    // variables, Insurance: Mathematics and Economics 12 (1993) 39-45
    let slam = lambda.sqrt();
    let b = 0.931 + 2.53 * slam;
    let a = -0.059 + 0.02483 * b;
    let vr = 0.9277 - 3.6224 / (b - 2.0);
    loop {
        let u = rng.random::<f64>() - 0.5;
        let v = rng.random::<f64>();
        let us = 0.5 - u.abs();
        let k = ((2.0 * a / us + b) * u + lambda + 0.43).floor();
        if us >= 0.07 && v <= vr {
            return k; // the quick acceptance (~86%): no logarithm
        }
        if k < 0.0 || (us < 0.013 && v > us) {
            continue;
        }
        let invalpha = 1.1239 + 1.1328 / (b - 3.4);
        let lhs = (v * invalpha / (a / (us * us) + b)).ln();
        if lhs <= -lambda + k * lambda.ln() - loggam(k + 1.0) {
            return k;
        }
    }
}

/// The widest per-block table (entries), and all blocks' tables together (16 bytes an entry:
/// they stay in cache); a wider count distribution takes the gamma-Poisson draw (`Slow`).
const TABLE_MAX: usize = 1 << 12;
const TABLES_MAX: usize = 1 << 16;
/// A table ends where the remaining tail mass is below this share of the mode's probability.
const TAIL: f64 = 1e-17;

/// One alias-table entry: a draw landing on it takes `a` when its fraction is below `thr`
/// (out of 2^64), else `b` (offsets from the block's lowest count).
#[derive(Clone, Copy, Debug)]
struct Alias {
    thr: u64,
    a: u32,
    b: u32,
}

/// A block without a table: a gamma-mixed Poisson (Poisson at m without a mixer).
#[derive(Clone, Debug)]
struct Slow {
    mix: Option<Gamma<f64>>,
    m: f64,
}

/// Per-block samplers: the block means are fixed across windows, so each block's count
/// distribution (negative-binomial at r = m / (d - 1), p = 1 / d, or Poisson at m) is tabulated
/// once, and one 64-bit uniform per draw picks from its Walker/Vose alias table: the high
/// part of u x n an entry, the low 64 bits its threshold (branch-free, O(1)).
struct Samplers {
    /// per block: the table's lowest count, offset and length (len 0: no block (NaN) when
    /// `slow` has no entry, else the slow draw `slow[off]`)
    lo: Vec<f64>,
    off: Vec<u32>,
    len: Vec<u32>,
    alias: Vec<Alias>,
    slow: Vec<Slow>,
}

/// The pmf of a block's count over [lo, lo + len), normalised (the tails beyond hold less
/// than TAIL x the mode's probability each), or None when wider than TABLE_MAX.
/// NB(r, p): P(k + 1) / P(k) = (k + r) / (k + 1) x q (q = 1 - p); Poisson(m): m / (k + 1).
fn pmf_table(m: f64, nb: Option<(f64, f64)>) -> Option<(u64, Vec<f64>)> {
    if m.is_nan() || m <= 0.0 {
        return Some((0, vec![1.0]));
    }
    // ratio P(k + 1) / P(k), and a bound on every later one (the tail's geometric factor)
    let up = |k: f64| -> (f64, f64) {
        match nb {
            Some((r, q)) => {
                let t = (k + r) / (k + 1.0) * q;
                (t, t.max(q))
            }
            None => {
                let t = m / (k + 1.0);
                (t, t)
            }
        }
    };
    let mode = match nb {
        Some((r, q)) if r > 1.0 => ((r - 1.0) * q / (1.0 - q)).floor(),
        Some(_) => 0.0,
        None => m.floor(),
    };
    // above the mode
    let mut hi = vec![1.0f64];
    let mut k = mode;
    loop {
        let (t, bound) = up(k);
        let next = hi[hi.len() - 1] * t;
        hi.push(next);
        k += 1.0;
        if bound < 1.0 && next < TAIL * (1.0 - bound) {
            break;
        }
        if hi.len() > TABLE_MAX {
            return None;
        }
    }
    // below the mode: P(k - 1) / P(k) = 1 / up(k - 1), shrinking towards 0
    let mut lo = Vec::new();
    let (mut k, mut p) = (mode, 1.0f64);
    while k > 0.0 {
        let t = 1.0 / up(k - 1.0).0;
        p *= t;
        lo.push(p);
        k -= 1.0;
        if t < 1.0 && p < TAIL * (1.0 - t) {
            break;
        }
        if lo.len() + hi.len() > TABLE_MAX {
            return None;
        }
    }
    let start = mode as u64 - lo.len() as u64;
    lo.reverse();
    lo.extend(hi);
    let inv = 1.0 / lo.iter().sum::<f64>();
    lo.iter_mut().for_each(|v| *v *= inv);
    Some((start, lo))
}

/// Walker/Vose alias table of a normalised pmf (thresholds out of 2^64).
fn alias_table(pmf: &[f64], out: &mut Vec<Alias>) {
    let n = pmf.len();
    let base = out.len();
    let mut p: Vec<f64> = pmf.iter().map(|v| v * n as f64).collect();
    out.extend((0..n as u32).map(|i| Alias {
        thr: u64::MAX,
        a: i,
        b: i,
    }));
    let (mut small, mut large) = (Vec::with_capacity(n), Vec::with_capacity(n));
    for (i, &v) in p.iter().enumerate() {
        if v < 1.0 {
            small.push(i)
        } else {
            large.push(i)
        }
    }
    while let (Some(s), Some(&l)) = (small.pop(), large.last()) {
        let e = &mut out[base + s];
        e.thr = (p[s] * 18_446_744_073_709_551_616.0) as u64; // x 2^64 (saturating)
        e.b = l as u32;
        p[l] -= 1.0 - p[s];
        if p[l] < 1.0 {
            large.pop();
            small.push(l);
        }
    }
    // the rest (rounding leftovers) keep thr = 2^64 - 1: always themselves
}

impl Samplers {
    fn new(spec: &NullSpec) -> Samplers {
        let nb_mix = spec.d > 1.0 + 1e-6;
        let b = spec.m.len();
        let mut s = Samplers {
            lo: vec![0.0; b],
            off: vec![0; b],
            len: vec![0; b],
            alias: Vec::new(),
            slow: Vec::new(),
        };
        for j in 0..b {
            if !spec.ok[j] {
                continue;
            }
            let m = if nb_mix {
                spec.m[j].max(1e-12)
            } else {
                spec.m[j]
            };
            let nbp = nb_mix.then(|| (m / (spec.d - 1.0), 1.0 - 1.0 / spec.d));
            match pmf_table(m, nbp).filter(|(_, p)| s.alias.len() + p.len() <= TABLES_MAX) {
                Some((lo, pmf)) => {
                    s.lo[j] = lo as f64;
                    s.off[j] = s.alias.len() as u32;
                    s.len[j] = pmf.len() as u32;
                    alias_table(&pmf, &mut s.alias);
                }
                None => {
                    s.off[j] = s.slow.len() as u32;
                    s.slow.push(Slow {
                        mix: if nb_mix {
                            Gamma::new(m / (spec.d - 1.0), spec.d - 1.0).ok()
                        } else {
                            None
                        },
                        m,
                    });
                    s.lo[j] = f64::NAN; // marks the slow draw
                }
            }
        }
        s
    }

    /// Block j's count (NaN without a block), one window at a time (`window_peak`; the
    /// batched kernel inlines the same draw across its lanes).
    #[cfg(test)]
    fn draw(&self, j: usize, rng: &mut Rng) -> f64 {
        let n = self.len[j];
        if n == 0 {
            return self.draw_rare(j, rng);
        }
        let r = rng.step() as u128 * n as u128;
        let e = self.alias[self.off[j] as usize + (r >> 64) as usize];
        let v = if (r as u64) < e.thr { e.a } else { e.b };
        self.lo[j] + v as f64
    }

    #[cold]
    #[inline(never)]
    fn draw_rare(&self, j: usize, rng: &mut Rng) -> f64 {
        if !self.lo[j].is_nan() {
            return f64::NAN; // no block
        }
        let Slow { mix, m } = &self.slow[self.off[j] as usize];
        let lambda = match mix {
            Some(g) => g.sample(rng),
            None => *m,
        };
        poisson(lambda, rng)
    }
}

/// One window's stream: xoshiro256++ seeded (SplitMix64) from the seed and the window index.
fn window_rng(seed: u64, i: usize) -> Rng {
    Rng::seed_from_u64(seed ^ (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

/// One simulated window's CUSUM peak, through every transform of `_null_h`, one window at a
/// time with select-based medians: the reference the batched kernel (`batch_body`) is checked
/// against (the same arithmetic, so the same peak to the bit).
#[cfg(test)]
fn window_peak(spec: &NullSpec, plan: &Plan, smp: &Samplers, i: usize) -> f64 {
    let b = spec.nb.len();
    let mut rng = window_rng(spec.seed, i);
    let mut buf = Vec::new();
    // 1. counts
    let x: Vec<f64> = (0..b)
        .map(|j| {
            let c = smp.draw(j, &mut rng);
            if spec.binomial && c > spec.nb[j] {
                spec.nb[j]
            } else {
                c
            }
        })
        .collect();
    // 2. centred on its own median share
    buf.extend(
        plan.ok
            .iter()
            .map(|&j| (x[j] * plan.inv_nb[j]) as f32 as f64),
    );
    let mut pc = if buf.is_empty() {
        f64::NAN
    } else {
        median(&mut buf)
    };
    if pc <= 0.0 {
        pc = plan.ok.iter().map(|&j| x[j]).sum::<f64>() / plan.tot;
    }
    pc = pc.clamp(0.5 / plan.tot, 1.0 - 1e-9);
    let f = 1.0 / (spec.disp * if spec.binomial { pc * (1.0 - pc) } else { pc }).sqrt();
    let mut z: Vec<f64> = (0..b)
        .map(|j| (x[j] - spec.nb[j] * pc) * (plan.inv_sqrt_nb[j] * f))
        .collect();
    // 3. episode_stage's transforms
    if let Some(at) = spec.at {
        let at = at.min(b);
        for (lo, hi) in [(0, at), (at, b)] {
            if lo < hi {
                let r: Vec<f64> = z[lo..hi].iter().map(|&v| v as f32 as f64).collect();
                let med = nan_median(&r, &mut buf);
                let med = if med.is_nan() { 0.0 } else { med };
                z[lo..hi].iter_mut().for_each(|v| *v -= med);
            }
        }
    }
    if spec.pre {
        for j in (1..b).rev() {
            let p = z[j - 1];
            z[j] = if p.is_nan() {
                f64::NAN
            } else {
                z[j] - spec.phi * p
            };
        }
        if b > 0 {
            z[0] = f64::NAN;
        }
    }
    let mut c = spec.r / spec.s;
    if b > 1 {
        let d: Vec<f64> = z.windows(2).map(|p| p[1] - p[0]).collect();
        let r: Vec<f64> = d.iter().map(|&v| v as f32 as f64).collect();
        let m1 = nan_median(&r, &mut buf);
        let r: Vec<f64> = d.iter().map(|&v| (v - m1).abs() as f32 as f64).collect();
        let sn = spec.mad_scale * nan_median(&r, &mut buf) / std::f64::consts::SQRT_2 / spec.s;
        if sn.is_finite() && sn > 1.0 {
            c /= sn;
        }
    }
    // 4. the CUSUM's largest value
    let w: Vec<f64> = z.iter().map(|v| v * c).collect();
    cusum_peak(&w, spec.k)
}

/// Simulated windows per batch: each stage runs over the batch's lanes at once (structure of
/// arrays: one `V` per block), so the medians' sorting networks and the transforms vectorise.
const L: usize = 16;
type V = [f64; L];
/// The medians' lanes: f32 (twice the lanes per vector; a median's relative error ~6e-8)
type V32 = [f32; L];

#[inline(always)]
fn narrow(v: &V) -> V32 {
    let mut o = [0.0f32; L];
    for l in 0..L {
        o[l] = v[l] as f32;
    }
    o
}

/// Batcher's odd-even merge sort network for n values (a power-of-two network whose
/// comparators beyond n are dropped: those positions would hold +inf and never move).
fn batcher(n: usize) -> Vec<(u32, u32)> {
    let size = n.next_power_of_two();
    let mut out = Vec::new();
    let mut p = 1;
    while p < size {
        let mut k = p;
        while k >= 1 {
            let mut j = k % p;
            while j + k < size {
                for i in 0..k.min(size - j - k) {
                    let (a, b) = (i + j, i + j + k);
                    if a / (2 * p) == b / (2 * p) && b < n {
                        out.push((a as u32, b as u32));
                    }
                }
                j += 2 * k;
            }
            k /= 2;
        }
        p *= 2;
    }
    out
}

/// A selection network for the median of n values: Batcher's network pruned to the
/// comparators the two middle positions depend on.
#[derive(Clone, Debug)]
struct MedianNet {
    n: usize,
    cmp: Vec<(u32, u32)>,
}

impl MedianNet {
    fn new(n: usize) -> MedianNet {
        let mut need = vec![false; n];
        if n > 0 {
            need[(n - 1) / 2] = true;
            need[n / 2] = true;
        }
        let mut cmp: Vec<(u32, u32)> = batcher(n)
            .into_iter()
            .rev()
            .filter(|&(a, b)| {
                let keep = need[a as usize] || need[b as usize];
                if keep {
                    need[a as usize] = true;
                    need[b as usize] = true;
                }
                keep
            })
            .collect();
        cmp.reverse();
        MedianNet { n, cmp }
    }

    /// Each lane's median of `v[..n]` (reordered; NaN-free), NaN when n is 0: the mean of the
    /// two middle values, as numpy's.
    #[inline(always)]
    fn median(&self, v: &mut [V32]) -> V {
        let v = &mut v[..self.n];
        for &(a, b) in &self.cmp {
            let (a, b) = (a as usize, b as usize);
            debug_assert!(a < b && b < v.len());
            // SAFETY: a < b < n = v.len() (every comparator of `batcher(n)`)
            let (x, y) = unsafe { (*v.get_unchecked(a), *v.get_unchecked(b)) };
            let mut lo = x;
            let mut hi = y;
            for l in 0..L {
                lo[l] = if y[l] < x[l] { y[l] } else { x[l] };
                hi[l] = if y[l] < x[l] { x[l] } else { y[l] };
            }
            // SAFETY: as above
            unsafe {
                *v.get_unchecked_mut(a) = lo;
                *v.get_unchecked_mut(b) = hi;
            }
        }
        match self.n {
            0 => [f64::NAN; L],
            n if n % 2 == 1 => map(|l| v[n / 2][l] as f64),
            n => {
                let (a, b) = (v[n / 2 - 1], v[n / 2]);
                map(|l| (a[l] as f64 + b[l] as f64) / 2.0)
            }
        }
    }
}

/// What every window shares: which blocks hold values at each stage (NaN where now has no
/// block: the same blocks in every simulated window), and the median networks.
struct Plan {
    /// now's blocks
    ok: Vec<usize>,
    share: MedianNet,
    /// the recurring step's two stretches: (lo, hi, now's blocks in [lo, hi), their network)
    halves: Vec<(usize, usize, Vec<usize>, MedianNet)>,
    /// a value after prewhitening (its own block and the one before it)
    pre_ok: Vec<bool>,
    /// k where both w[k] and w[k + 1] hold values (the successive differences)
    diffs: Vec<usize>,
    diff: MedianNet,
    tot: f64,
    /// 1 / n and 1 / sqrt(n) per block (0 without a block)
    inv_nb: Vec<f64>,
    inv_sqrt_nb: Vec<f64>,
}

impl Plan {
    fn new(spec: &NullSpec) -> Plan {
        let b = spec.nb.len();
        let ok: Vec<usize> = (0..b).filter(|&j| spec.ok[j]).collect();
        let halves = match spec.at {
            Some(at) => {
                let at = at.min(b);
                [(0, at), (at, b)]
                    .into_iter()
                    .filter(|(lo, hi)| lo < hi)
                    .map(|(lo, hi)| {
                        let idx: Vec<usize> = (lo..hi).filter(|&j| spec.ok[j]).collect();
                        let net = MedianNet::new(idx.len());
                        (lo, hi, idx, net)
                    })
                    .collect()
            }
            None => Vec::new(),
        };
        let valid: Vec<bool> = if spec.pre {
            (0..b)
                .map(|j| j > 0 && spec.ok[j - 1] && spec.ok[j])
                .collect()
        } else {
            spec.ok.clone()
        };
        let diffs: Vec<usize> = (0..b.saturating_sub(1))
            .filter(|&k| valid[k] && valid[k + 1])
            .collect();
        Plan {
            share: MedianNet::new(ok.len()),
            diff: MedianNet::new(diffs.len()),
            ok,
            halves,
            pre_ok: valid,
            diffs,
            tot: spec.nb.iter().sum(),
            inv_nb: spec
                .nb
                .iter()
                .map(|&n| if n > 0.0 { 1.0 / n } else { 0.0 })
                .collect(),
            inv_sqrt_nb: spec
                .nb
                .iter()
                .map(|&n| if n > 0.0 { 1.0 / n.sqrt() } else { 0.0 })
                .collect(),
        }
    }
}

/// Scratch space reused across one thread's batches.
#[derive(Default)]
struct Lanes {
    x: Vec<V>,
    z: Vec<V>,
    s: Vec<V32>,
    t: Vec<V32>,
}

/// The lanes' values of f (a plain loop: `array::from_fn` does not always inline).
#[inline(always)]
fn map<F: Fn(usize) -> f64>(f: F) -> V {
    let mut o = [0.0; L];
    for (l, v) in o.iter_mut().enumerate() {
        *v = f(l);
    }
    o
}

/// Batch g's CUSUM peaks (windows g L .. g L + L), through every transform of `_null_h`;
/// lane l is window g L + l's own stream, so it equals `window_peak` for that window.
#[inline(always)]
fn batch_body(spec: &NullSpec, plan: &Plan, smp: &Samplers, g: usize, w: &mut Lanes) -> V {
    let b = spec.nb.len();
    // the lanes' xoshiro256++ states, one array per word (the steps vectorise across lanes)
    let mut st = [[0u64; L]; 4];
    for l in 0..L {
        let r = window_rng(spec.seed, g * L + l);
        for (k, w) in st.iter_mut().enumerate() {
            w[l] = r.0[k];
        }
    }
    let Lanes { x, z, s, t } = w;
    for v in [&mut *x, &mut *z] {
        v.resize(b, [0.0; L]);
    }
    for v in [&mut *s, &mut *t] {
        v.resize(b, [0.0; L]);
    }
    // 1. counts (as `Samplers::draw`, lane by lane)
    for j in 0..b {
        let cap = if spec.binomial {
            spec.nb[j]
        } else {
            f64::INFINITY
        };
        let n = smp.len[j];
        if n == 0 {
            for l in 0..L {
                let mut r = Rng(std::array::from_fn(|k| st[k][l]));
                let c = smp.draw_rare(j, &mut r);
                (0..4).for_each(|k| st[k][l] = r.0[k]);
                x[j][l] = if c > cap { cap } else { c }; // NaN (no block) stays NaN
            }
            continue;
        }
        let mut u = [0u64; L];
        for l in 0..L {
            let [s0, s1, s2, s3] = [st[0][l], st[1][l], st[2][l], st[3][l]];
            u[l] = s0.wrapping_add(s3).rotate_left(23).wrapping_add(s0);
            let t = s1 << 17;
            let s2 = s2 ^ s0;
            let s3 = s3 ^ s1;
            st[1][l] = s1 ^ s2;
            st[0][l] = s0 ^ s3;
            st[2][l] = s2 ^ t;
            st[3][l] = s3.rotate_left(45);
        }
        let (off, lo) = (smp.off[j] as usize, smp.lo[j]);
        let tab = &smp.alias[off..off + n as usize];
        for l in 0..L {
            let r = u[l] as u128 * n as u128;
            let e = tab[(r >> 64) as usize];
            let c = lo + (if (r as u64) < e.thr { e.a } else { e.b }) as f64;
            x[j][l] = if c > cap { cap } else { c };
        }
    }
    // 2. centred on its own median share
    for (k, &j) in plan.ok.iter().enumerate() {
        let inv = plan.inv_nb[j];
        s[k] = narrow(&map(|l| x[j][l] * inv));
    }
    let mut pc = plan.share.median(s);
    for l in 0..L {
        if pc[l] <= 0.0 {
            pc[l] = plan.ok.iter().map(|&j| x[j][l]).sum::<f64>() / plan.tot;
        }
        pc[l] = pc[l].clamp(0.5 / plan.tot, 1.0 - 1e-9);
    }
    // (x - n pc) / sqrt(disp var), var = n pc (1 - pc) (binomial) or n pc: sqrt(n) per block
    let f = map(|l| {
        let v = if spec.binomial {
            pc[l] * (1.0 - pc[l])
        } else {
            pc[l]
        };
        1.0 / (spec.disp * v).sqrt()
    });
    for j in 0..b {
        let (n, r) = (spec.nb[j], plan.inv_sqrt_nb[j]);
        z[j] = map(|l| (x[j][l] - n * pc[l]) * (r * f[l]));
    }
    // 3. episode_stage's transforms
    for (lo, hi, idx, net) in &plan.halves {
        for (k, &j) in idx.iter().enumerate() {
            s[k] = narrow(&z[j]);
        }
        let med = net.median(s);
        let med = map(|l| if med[l].is_nan() { 0.0 } else { med[l] });
        for v in &mut z[*lo..*hi] {
            *v = map(|l| v[l] - med[l]);
        }
    }
    if spec.pre {
        for j in (1..b).rev() {
            let p = z[j - 1];
            z[j] = if plan.pre_ok[j] {
                map(|l| z[j][l] - spec.phi * p[l])
            } else {
                [f64::NAN; L]
            };
        }
        if b > 0 {
            z[0] = [f64::NAN; L];
        }
    }
    // the reference scale s, now's own spread sn when wider (the successive differences' MAD,
    // in units of s), the sigma scenario r: one factor r / (s max(sn, 1)) in the CUSUM
    let mut c = [spec.r / spec.s; L];
    if b > 1 {
        for (k, &i) in plan.diffs.iter().enumerate() {
            x[k] = map(|l| z[i + 1][l] - z[i][l]); // the counts are spent
            t[k] = narrow(&x[k]);
        }
        let m1 = plan.diff.median(t);
        for (k, v) in x[..plan.diffs.len()].iter().enumerate() {
            s[k] = narrow(&map(|l| (v[l] - m1[l]).abs()));
        }
        let mad = plan.diff.median(s);
        for l in 0..L {
            let sn = spec.mad_scale * mad[l] / std::f64::consts::SQRT_2 / spec.s;
            if sn.is_finite() && sn > 1.0 {
                c[l] /= sn;
            }
        }
    }
    // 4. the CUSUM's largest value (a NaN block drains each side by k)
    let (mut hi, mut lo, mut top): (V, V, V) = ([0.0; L], [0.0; L], [0.0; L]);
    let k = spec.k;
    for v in z.iter() {
        for l in 0..L {
            let x = if v[l].is_nan() { 0.0 } else { v[l] * c[l] };
            let h = hi[l] + x - k;
            let o = lo[l] - x - k;
            hi[l] = if h > 0.0 { h } else { 0.0 };
            lo[l] = if o > 0.0 { o } else { 0.0 };
            let t = if hi[l] > lo[l] { hi[l] } else { lo[l] };
            top[l] = if t > top[l] { t } else { top[l] };
        }
    }
    top
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn batch_avx2(spec: &NullSpec, plan: &Plan, smp: &Samplers, g: usize, w: &mut Lanes) -> V {
    batch_body(spec, plan, smp, g, w)
}

fn batch_plain(spec: &NullSpec, plan: &Plan, smp: &Samplers, g: usize, w: &mut Lanes) -> V {
    batch_body(spec, plan, smp, g, w)
}

/// The simulated windows' CUSUM peaks, in window order.
pub fn peaks(spec: &NullSpec) -> Vec<f64> {
    let smp = Samplers::new(spec);
    let plan = Plan::new(spec);
    #[cfg(target_arch = "x86_64")]
    let avx2 = is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let avx2 = false;
    let mut out = vec![0.0; spec.sims.div_ceil(L) * L];
    out.par_chunks_mut(L)
        .with_min_len(16)
        .enumerate()
        .for_each_init(Lanes::default, |w, (g, o)| {
            #[cfg(target_arch = "x86_64")]
            let p = if avx2 {
                // SAFETY: the CPU has AVX2 (checked above)
                unsafe { batch_avx2(spec, &plan, &smp, g, w) }
            } else {
                batch_plain(spec, &plan, &smp, g, w)
            };
            #[cfg(not(target_arch = "x86_64"))]
            let p = {
                let _ = avx2;
                batch_plain(spec, &plan, &smp, g, w)
            };
            o.copy_from_slice(&p);
        });
    out.truncate(spec.sims);
    out
}

/// h: the peaks' order statistic with a 90% one-sided margin for the simulation's noise.
pub fn null_h(spec: &NullSpec) -> f64 {
    let mut p = peaks(spec);
    let n = p.len();
    if n == 0 {
        return f64::NAN;
    }
    let nf = n as f64;
    let over = nf * spec.alpha - 1.28 * (nf * spec.alpha * (1.0 - spec.alpha)).sqrt();
    let i = ((nf - over).ceil() - 1.0).max(0.0).min((n - 1) as f64) as usize;
    let (_, v, _) = p.select_nth_unstable_by(i, f64::total_cmp);
    *v
}

/// Bench only: the per-call setup alone (count tables and median networks), its size.
#[doc(hidden)]
pub fn setup_only(spec: &NullSpec) -> usize {
    let (smp, plan) = (Samplers::new(spec), Plan::new(spec));
    smp.alias.len() + plan.share.cmp.len()
}

#[cfg(feature = "python")]
mod python {
    use super::{NullSpec, null_h as h};
    use pyo3::prelude::*;

    /// h for a count role's in-control windows (`CountNull.h` in analysis/verdicts.py).
    #[pyfunction]
    #[pyo3(signature = (m, nb, ok, d, disp, binomial, sims, at, pre, phi, s, r, alpha, seed, mad_scale, k))]
    #[allow(clippy::too_many_arguments)]
    fn null_h(
        py: Python<'_>,
        m: Vec<f64>,
        nb: Vec<f64>,
        ok: Vec<bool>,
        d: f64,
        disp: f64,
        binomial: bool,
        sims: usize,
        at: Option<usize>,
        pre: bool,
        phi: f64,
        s: f64,
        r: f64,
        alpha: f64,
        seed: u64,
        mad_scale: f64,
        k: f64,
    ) -> PyResult<f64> {
        if nb.len() != m.len() || ok.len() != m.len() {
            return Err(pyo3::exceptions::PyValueError::new_err(
                "m, nb and ok differ in length",
            ));
        }
        let spec = NullSpec {
            m,
            nb,
            ok,
            d,
            disp,
            binomial,
            sims,
            at,
            pre,
            phi,
            s,
            r,
            alpha,
            seed,
            mad_scale,
            k,
        };
        Ok(py.detach(|| h(&spec)))
    }

    #[pymodule]
    fn tn_nullsim(m: &Bound<'_, PyModule>) -> PyResult<()> {
        m.add_function(wrap_pyfunction!(null_h, m)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(d: f64) -> NullSpec {
        NullSpec {
            m: vec![10.0; 60],
            nb: vec![1000.0; 60],
            ok: vec![true; 60],
            d,
            disp: 1.0,
            binomial: true,
            sims: 4000,
            at: None,
            pre: false,
            phi: 0.0,
            s: 1.0,
            r: 1.0,
            alpha: 0.05 / 6.0,
            seed: 0x7582,
            mad_scale: 1.482_602_218_505_602,
            k: 0.5,
        }
    }

    #[test]
    fn median_matches_numpy() {
        assert_eq!(median(&mut [3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&mut [4.0, 1.0, 3.0, 2.0]), 2.5);
        assert_eq!(median(&mut [5.0]), 5.0);
        assert!(nan_median(&[f64::NAN, f64::NAN], &mut Vec::new()).is_nan());
        assert_eq!(nan_median(&[f64::NAN, 1.0, 3.0], &mut Vec::new()), 2.0);
    }

    #[test]
    fn cusum_peak_drains_by_k_and_nan_is_zero() {
        assert_eq!(cusum_peak(&[1.0, 1.0, f64::NAN, -3.0], 0.5), 2.5);
        assert_eq!(cusum_peak(&[0.2, -0.2], 0.5), 0.0);
    }

    /// log P(k): negative-binomial(r, p) or Poisson(m)
    fn log_pmf(k: f64, m: f64, nb: Option<(f64, f64)>) -> f64 {
        match nb {
            Some((r, q)) => {
                // lgamma(k + r) - lgamma(r) - lgamma(k + 1) + r ln p + k ln q; loggam needs > 0
                loggam(k + r) - loggam(r) - loggam(k + 1.0) + r * (1.0 - q).ln() + k * q.ln()
            }
            None => -m + k * m.ln() - loggam(k + 1.0),
        }
    }

    const CASES: [(f64, f64); 9] = [
        (10.0, 1.0),
        (0.02, 1.0),
        (0.0, 1.0),
        (700.0, 1.0),
        (10.0, 3.0),
        (1e-12, 2.0),
        (0.4, 6.0),
        (150.0, 1.7),
        (3.0, 40.0),
    ];

    fn table(m: f64, d: f64) -> (u64, Vec<f64>, Option<(f64, f64)>) {
        let nb = (d > 1.0).then(|| (m / (d - 1.0), 1.0 - 1.0 / d));
        let (lo, p) = pmf_table(m, nb).unwrap();
        (lo, p, nb)
    }

    #[test]
    fn tables_hold_the_negative_binomial_and_poisson_pmf() {
        for (m, d) in CASES {
            let (lo, p, nb) = table(m, d);
            assert!((p.iter().sum::<f64>() - 1.0).abs() < 1e-14, "{m} {d}");
            let ks = (0..p.len()).map(|i| (lo + i as u64) as f64);
            let mean: f64 = ks.clone().zip(&p).map(|(k, p)| k * p).sum();
            let var: f64 = ks
                .clone()
                .zip(&p)
                .map(|(k, p)| (k - mean).powi(2) * p)
                .sum();
            assert!(
                (mean - m).abs() <= 1e-9 * m.max(1e-3),
                "{m} {d}: mean {mean}"
            );
            assert!(
                (var - d * m).abs() <= 1e-8 * (d * m).max(1e-3),
                "{m} {d}: var {var}"
            );
            if m > 0.0 {
                for (k, &q) in ks.zip(&p) {
                    let want = log_pmf(k, m, nb).exp();
                    assert!(
                        (q - want).abs() < 1e-10 * want + 1e-16,
                        "{m} {d} {k}: {q} {want}"
                    );
                }
            }
            // the tails beyond the table: below 1e-15 of the probability
            if lo > 0 {
                assert!(log_pmf(lo as f64 - 1.0, m, nb).exp() < 1e-16, "{m} {d}");
            }
            let top = (lo + p.len() as u64) as f64;
            if m > 0.0 {
                assert!(log_pmf(top, m, nb).exp() < 1e-16, "{m} {d}");
            }
        }
        assert!(pmf_table(1e7, None).is_none()); // too wide: the gamma-Poisson draw
    }

    #[test]
    fn alias_tables_reproduce_their_pmf() {
        for (m, d) in CASES {
            let (_, p, _) = table(m, d);
            let mut t = Vec::new();
            alias_table(&p, &mut t);
            let n = p.len() as f64;
            let mut got = vec![0.0; p.len()];
            for e in &t {
                let f = e.thr as f64 / 18_446_744_073_709_551_616.0;
                got[e.a as usize] += f / n;
                got[e.b as usize] += (1.0 - f) / n;
            }
            for (g, w) in got.iter().zip(&p) {
                assert!((g - w).abs() < 1e-12 * w + 1e-17, "{m} {d}: {g} {w}");
            }
        }
    }

    #[test]
    fn drawn_counts_have_the_count_pmf() {
        // the table draw and the gamma-Poisson draw (a block too wide for a table): the
        // frequency of each count against the pmf within 5 binomial sd, and the moments
        let n = 300_000usize;
        let mut s = spec(3.0);
        s.binomial = false;
        s.m = vec![10.0, 2e6];
        s.nb = vec![1000.0, 1e7];
        s.ok = vec![true, true];
        let smp = Samplers::new(&s);
        assert!(smp.len[0] > 0 && smp.len[1] == 0, "a table and a slow draw");
        for (j, m) in [(0, 10.0), (1, 2e6)] {
            let mut rng = window_rng(9, j);
            let xs: Vec<f64> = (0..n).map(|_| smp.draw(j, &mut rng)).collect();
            let mean = xs.iter().sum::<f64>() / n as f64;
            let var = xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1) as f64;
            let se = (3.0 * m / n as f64).sqrt();
            assert!((mean - m).abs() < 5.0 * se, "{m}: mean {mean}");
            assert!(
                (var / mean - 3.0).abs() < 0.05,
                "{m}: var/mean {}",
                var / mean
            );
            if j == 0 {
                let nb = Some((m / 2.0, 2.0 / 3.0));
                for k in 0..40 {
                    let p = log_pmf(k as f64, m, nb).exp();
                    let f = xs.iter().filter(|&&x| x == k as f64).count() as f64 / n as f64;
                    let sd = (p * (1.0 - p) / n as f64).sqrt();
                    assert!((f - p).abs() < 5.0 * sd + 1e-9, "k {k}: {f} vs {p}");
                }
            }
        }
    }

    #[test]
    fn median_networks_select_the_median_and_batcher_sorts() {
        let mut rng = window_rng(3, 3);
        for n in 0..=140usize {
            let mut v: Vec<V32> = (0..n)
                .map(|_| std::array::from_fn(|_| rng.random::<f32>()))
                .collect();
            // ties, as counts make them
            for i in (0..n).step_by(3) {
                v[i] = narrow(&map(|l| (v[i][l] as f64 * 4.0).floor()));
            }
            let want: Vec<f64> = (0..L)
                .map(|l| {
                    let mut c: Vec<f64> = v.iter().map(|x| x[l] as f64).collect();
                    if c.is_empty() {
                        f64::NAN
                    } else {
                        median(&mut c)
                    }
                })
                .collect();
            let mut sorted: Vec<f32> = v.iter().map(|x| x[0]).collect();
            for (a, b) in batcher(n) {
                let (a, b) = (a as usize, b as usize);
                if sorted[b] < sorted[a] {
                    sorted.swap(a, b);
                }
            }
            assert!(sorted.windows(2).all(|p| p[0] <= p[1]), "{n}");
            let got = MedianNet::new(n).median(&mut v);
            for l in 0..L {
                assert!(got[l] == want[l] || (n == 0 && got[l].is_nan()), "{n} {l}");
            }
        }
    }

    fn cases() -> Vec<NullSpec> {
        let base = |d| NullSpec {
            sims: 203, // not a multiple of the batch
            disp: 1.4,
            s: 1.1,
            r: 1.05,
            ..spec(d)
        };
        let mut out = Vec::new();
        for d in [1.0, 2.5] {
            for (at, pre) in [
                (None, false),
                (Some(31), true),
                (Some(0), false),
                (Some(70), true),
            ] {
                for binomial in [true, false] {
                    let mut s = base(d);
                    (s.at, s.pre, s.phi, s.binomial) = (at, pre, 0.3, binomial);
                    for j in [0, 5, 6, 40] {
                        (s.ok[j], s.nb[j], s.m[j]) = (false, 0.0, 0.0);
                    }
                    s.m[10] = 3e6; // a block without a table
                    s.nb[10] = 1e7;
                    s.m[11] = 0.0; // a block that never counts
                    out.push(s);
                }
            }
        }
        let mut s = base(1.0);
        s.m = (0..60).map(|j| 0.003 * j as f64).collect(); // sparse: the median share is 0
        out.push(s);
        for b in [0, 1, 2] {
            let mut s = base(2.0);
            s.m.truncate(b);
            s.nb.truncate(b);
            s.ok.truncate(b);
            s.pre = true;
            out.push(s);
        }
        let mut s = base(2.0);
        s.ok = vec![false; 60];
        s.at = Some(30);
        out.push(s);
        out
    }

    #[test]
    fn the_batched_kernel_equals_the_one_window_reference() {
        for s in cases() {
            let (plan, smp) = (Plan::new(&s), Samplers::new(&s));
            let p = peaks(&s);
            assert_eq!(p.len(), s.sims);
            for (i, &v) in p.iter().enumerate() {
                assert_eq!(
                    v.to_bits(),
                    window_peak(&s, &plan, &smp, i).to_bits(),
                    "{i}: {s:?}"
                );
            }
            // the portable build (no AVX2) gives the same peaks
            let mut w = Lanes::default();
            for g in 0..s.sims / L {
                assert_eq!(
                    batch_plain(&s, &plan, &smp, g, &mut w)[..],
                    p[g * L..g * L + L]
                );
            }
            assert!(p.iter().all(|v| v.is_finite() && *v >= 0.0));
        }
    }

    #[test]
    fn poisson_deviates_have_the_poisson_pmf() {
        // both algorithms (multiplication below 10, PTRS above): frequencies of k against the
        // pmf, within 5 binomial sd each, and the mean and variance
        let n = 400_000usize;
        for lambda in [0.3, 4.0, 9.9, 19.9, 20.0, 25.0, 300.0] {
            let mut rng = window_rng(7, 1);
            let xs: Vec<f64> = (0..n).map(|_| poisson(lambda, &mut rng)).collect();
            let mean = xs.iter().sum::<f64>() / n as f64;
            let var = xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1) as f64;
            let se = (lambda / n as f64).sqrt();
            assert!(
                (mean - lambda).abs() < 5.0 * se,
                "lambda {lambda}: mean {mean}"
            );
            assert!(
                (var / lambda - 1.0).abs() < 0.02,
                "lambda {lambda}: var {var}"
            );
            let mode = lambda.floor();
            for k in [mode - 2.0, mode, mode + 2.0]
                .into_iter()
                .filter(|&k| k >= 0.0)
            {
                let p = (-lambda + k * lambda.ln() - loggam(k + 1.0)).exp();
                let f = xs.iter().filter(|&&x| x == k).count() as f64 / n as f64;
                let sd = (p * (1.0 - p) / n as f64).sqrt();
                assert!(
                    (f - p).abs() < 5.0 * sd,
                    "lambda {lambda} k {k}: {f} vs {p}"
                );
            }
        }
        assert_eq!(poisson(0.0, &mut window_rng(1, 1)), 0.0);
    }

    #[test]
    fn loggam_is_log_factorial() {
        let mut f = 0.0f64;
        for k in 1..30 {
            f += (k as f64).ln();
            assert!(
                (loggam(k as f64 + 1.0) - f).abs() < 1e-10 * f.max(1.0),
                "{k}"
            );
        }
    }

    #[test]
    fn the_rng_is_rand_xoshiros_xoshiro256plusplus() {
        use rand::{Rng as _, SeedableRng};
        for seed in [0u64, 1, 0x7582, u64::MAX] {
            let mut a = Rng::seed_from_u64(seed);
            let mut b = rand_xoshiro::Xoshiro256PlusPlus::seed_from_u64(seed);
            for _ in 0..1000 {
                assert_eq!(a.step(), b.next_u64());
            }
            let (x, y): (f64, f64) = (a.random(), b.random());
            assert_eq!(x, y);
        }
    }

    #[test]
    fn h_is_seeded_thread_count_free_and_grows_with_dispersion() {
        let s = spec(3.0);
        let h1 = null_h(&s);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        assert_eq!(pool.install(|| null_h(&s)), h1);
        let h_pois = null_h(&spec(1.0));
        assert!(h1 > h_pois && h_pois > 0.0, "{h1} {h_pois}");
    }
}
