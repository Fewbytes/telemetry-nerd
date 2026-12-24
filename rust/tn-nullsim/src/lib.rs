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
//! and the window index), so h does not depend on the number of threads. Poisson deviates use
//! numpy's two algorithms (multiplication, Hörmann's PTRS), switching at lambda 20 (numpy: 10).

use rand::{RngExt, SeedableRng};
use rand_distr::{Distribution, Gamma};
use rand_xoshiro::Xoshiro256PlusPlus;
use rayon::prelude::*;

type Rng = Xoshiro256PlusPlus;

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

/// Per-block gamma mixing distributions (None: Poisson at m, or no block).
fn mixers(spec: &NullSpec) -> Vec<Option<Gamma<f64>>> {
    let nb_mix = spec.d > 1.0 + 1e-6;
    spec.m
        .iter()
        .zip(&spec.ok)
        .map(|(&m, &ok)| {
            if ok && nb_mix {
                Gamma::new(m.max(1e-12) / (spec.d - 1.0), spec.d - 1.0).ok()
            } else {
                None
            }
        })
        .collect()
}

/// One window's stream: xoshiro256++ seeded (SplitMix64) from the seed and the window index.
fn window_rng(seed: u64, i: usize) -> Rng {
    Rng::seed_from_u64(seed ^ (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

/// Scratch space reused across one thread's windows.
#[derive(Default)]
struct Scratch {
    x: Vec<f64>,
    z: Vec<f64>,
    d: Vec<f64>,
    buf: Vec<f64>,
}

/// One simulated window's CUSUM peak, through every transform of `_null_h`.
fn window_peak(
    spec: &NullSpec,
    mix: &[Option<Gamma<f64>>],
    tot: f64,
    i: usize,
    w: &mut Scratch,
) -> f64 {
    let b = spec.nb.len();
    let mut rng = window_rng(spec.seed, i);
    let Scratch { x, z, d, buf } = w;
    // 1. counts
    x.clear();
    for j in 0..b {
        if !spec.ok[j] {
            x.push(f64::NAN);
            continue;
        }
        let lambda = match &mix[j] {
            Some(g) => g.sample(&mut rng),
            None => spec.m[j],
        };
        let c = poisson(lambda, &mut rng);
        x.push(if spec.binomial { c.min(spec.nb[j]) } else { c });
    }
    // 2. centred on its own median share
    buf.clear();
    buf.extend((0..b).filter(|&j| spec.ok[j]).map(|j| x[j] / spec.nb[j]));
    let mut pc = if buf.is_empty() {
        f64::NAN
    } else {
        median(buf)
    };
    if pc <= 0.0 {
        pc = x.iter().filter(|v| !v.is_nan()).sum::<f64>() / tot;
    }
    pc = pc.clamp(0.5 / tot, 1.0 - 1e-9);
    z.clear();
    z.extend((0..b).map(|j| {
        let n = spec.nb[j];
        let var = if spec.binomial {
            n * pc * (1.0 - pc)
        } else {
            n * pc
        };
        (x[j] - n * pc) / (spec.disp * var).sqrt()
    }));
    // 3. episode_stage's transforms
    if let Some(at) = spec.at {
        let at = at.min(b);
        for (lo, hi) in [(0, at), (at, b)] {
            if lo < hi {
                let med = nan_median(&z[lo..hi], buf);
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
    z.iter_mut().for_each(|v| *v /= spec.s);
    if b > 1 {
        d.clear();
        d.extend(z.windows(2).map(|p| p[1] - p[0]));
        let m1 = nan_median(d, buf);
        d.iter_mut().for_each(|v| *v = (*v - m1).abs());
        let sn = spec.mad_scale * nan_median(d, buf) / std::f64::consts::SQRT_2;
        if sn.is_finite() && sn > 1.0 {
            z.iter_mut().for_each(|v| *v /= sn);
        }
    }
    if spec.r != 1.0 {
        z.iter_mut().for_each(|v| *v *= spec.r);
    }
    // 4. the CUSUM's largest value
    cusum_peak(z, spec.k)
}

/// The simulated windows' CUSUM peaks, in window order.
pub fn peaks(spec: &NullSpec) -> Vec<f64> {
    let mix = mixers(spec);
    let tot: f64 = spec.nb.iter().sum();
    (0..spec.sims)
        .into_par_iter()
        .with_min_len(256)
        .map_init(Scratch::default, |w, i| window_peak(spec, &mix, tot, i, w))
        .collect()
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

    #[test]
    fn counts_have_the_negative_binomial_mean_and_variance() {
        let mut s = spec(3.0);
        s.binomial = false;
        let mix = mixers(&s);
        let mut rng = window_rng(1, 0);
        let n = 200_000;
        let xs: Vec<f64> = (0..n)
            .map(|_| poisson(mix[0].as_ref().unwrap().sample(&mut rng), &mut rng))
            .collect();
        let mean = xs.iter().sum::<f64>() / n as f64;
        let var = xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1) as f64;
        assert!((mean - 10.0).abs() < 0.05, "mean {mean}");
        assert!((var / mean - 3.0).abs() < 0.05, "var/mean {}", var / mean);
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

    #[test]
    fn missing_blocks_step_and_prewhitening_run() {
        let mut s = spec(2.0);
        s.ok[5] = false;
        s.nb[5] = 0.0;
        s.m[5] = 0.0;
        s.at = Some(30);
        s.pre = true;
        s.phi = 0.3;
        assert!(null_h(&s).is_finite());
    }
}
