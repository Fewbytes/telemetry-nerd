//! `cargo run --release --example bench`: one null_h call (60 blocks, 7200 windows: alpha
//! 0.05 / 12) on 1 and 8 threads, and its count draws alone; min over repeats (ms).
use std::time::Instant;
use tn_nullsim::{NullSpec, null_h};

fn best<F: FnMut() -> f64>(n: usize, mut f: F) -> (f64, f64) {
    let mut t_min = f64::INFINITY;
    let mut v = 0.0;
    for _ in 0..n {
        let t = Instant::now();
        v = f();
        t_min = t_min.min(t.elapsed().as_secs_f64() * 1e3);
    }
    (t_min, v)
}

fn main() {
    let spec = |d: f64, at: Option<usize>, pre: bool| NullSpec {
        m: (0..60).map(|j| 8.0 + (j % 5) as f64).collect(),
        nb: (0..60).map(|j| 800.0 + 7.0 * j as f64).collect(),
        ok: vec![true; 60],
        d,
        disp: 1.5,
        binomial: true,
        sims: 7200,
        at,
        pre,
        phi: 0.3,
        s: 1.1,
        r: 1.05,
        alpha: 0.05 / 6.0,
        seed: 0x7582,
        mad_scale: 1.482_602_218_505_602,
        k: 0.5,
    };
    let pools: Vec<_> = [1, 8]
        .iter()
        .map(|&n| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(n)
                .build()
                .unwrap()
        })
        .collect();
    {
        use rand::{RngExt, SeedableRng};
        let (tu, _) = best(10, || {
            let mut acc = 0.0;
            for i in 0..7200u64 {
                let mut rng = rand_xoshiro::Xoshiro256PlusPlus::seed_from_u64(i);
                for _ in 0..60 {
                    acc += rng.random::<f64>();
                }
            }
            acc
        });
        println!("432k uniforms (7200 streams): {tu:.2} ms");
    }
    for (d, at, pre) in [(3.0, None, false), (3.0, Some(30), true), (1.0, None, true)] {
        let s = spec(d, at, pre);
        let (td, _) = best(10, || tn_nullsim::setup_only(&s) as f64);
        let (t1, h) = best(20, || pools[0].install(|| null_h(&s)));
        let (t8, _) = best(20, || pools[1].install(|| null_h(&s)));
        println!(
            "d={d} at={at:?} pre={pre}: h {h:.4}; setup {td:.3} ms, h {t1:.2} ms (1 thread), {t8:.2} ms (8 threads)"
        );
    }
}
