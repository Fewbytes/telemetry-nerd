//! `cargo run --release --example bench`: Poisson draws, medians, and one null_h call on one
//! thread (60 blocks, 7200 windows: alpha 0.05 / 12).
use std::time::Instant;
use tn_nullsim::{NullSpec, null_h};

fn main() {
    let spec = |d: f64, sims: usize| NullSpec {
        m: vec![10.0; 60],
        nb: vec![1000.0; 60],
        ok: vec![true; 60],
        d,
        disp: 1.5,
        binomial: true,
        sims,
        at: Some(30),
        pre: true,
        phi: 0.3,
        s: 1.1,
        r: 1.05,
        alpha: 0.05 / 6.0,
        seed: 0x7582,
        mad_scale: 1.482_602_218_505_602,
        k: 0.5,
    };
    {
        use rand::{RngExt, SeedableRng};
        let mut rng = rand_xoshiro::Xoshiro256PlusPlus::seed_from_u64(1);
        let mut acc = 0.0;
        for lam in [3.0, 5.0, 9.9, 10.0, 15.0, 30.0, 100.0] {
            let t = Instant::now();
            for _ in 0..432_000 {
                acc += tn_nullsim::poisson(lam, &mut rng);
            }
            println!(
                "  poisson({lam}): {:.1} ns/draw",
                t.elapsed().as_secs_f64() * 1e9 / 432e3
            );
        }
        let t = Instant::now();
        for _ in 0..432_000 {
            acc += rng.random::<f64>();
        }
        println!(
            "432k uniforms: {:.2} ms ({acc})",
            t.elapsed().as_secs_f64() * 1e3
        );
        let mut v: Vec<f64> = (0..60).map(|_| rng.random::<f64>()).collect();
        let t = Instant::now();
        for _ in 0..28_800 {
            v[0] = rng.random::<f64>();
            acc += tn_nullsim::median(&mut v);
        }
        println!(
            "28.8k medians of 60: {:.1} ms ({acc})",
            t.elapsed().as_secs_f64() * 1e3
        );
    }
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    for d in [1.0, 3.0] {
        let s = spec(d, 7200);
        let t = Instant::now();
        let n = 20;
        let mut h = 0.0;
        for _ in 0..n {
            h = pool.install(|| null_h(&s));
        }
        println!(
            "d={d}: h {h:.4}, {:.1} ms/call (1 thread)",
            t.elapsed().as_secs_f64() * 1e3 / n as f64
        );
    }
}
