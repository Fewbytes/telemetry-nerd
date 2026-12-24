# tn-nullsim

Optional Rust kernel for the verdict episode stage's count null (bead 69ix.8). It computes
the CUSUM threshold h for a skewed count role: the (1 - alpha) quantile of the largest
excursion over simulated in-control windows. In Python this is `CountNull.draw` plus `_null_h`
in `src/telemetry_nerd/analysis/verdicts.py`. That module's docstrings state the model (a
negative-binomial count at the cautious phi, each window centred on its own median, then
episode_stage's transforms). This crate is a port of the same model.

`verdicts.py` uses the kernel when `import tn_nullsim` succeeds. Otherwise it falls back to
the numpy path, which is the reference implementation. The package is not a dependency of
telemetry-nerd: it is not in `pyproject.toml`, `uv.lock`, the wheel or the images. CI and the
line run without it until the Rust toolchain is on the line (69ix.3 / 69ix.3.1).

## Differences from the numpy path

- **RNG stream.** Each simulated window draws from its own xoshiro256++ stream, seeded from
  `NULL_SEED` and the window's index. h is therefore seeded and does not depend on the number
  of threads, but it is not numpy's PCG64 stream. h differs from the Python path within the
  simulation's own noise, with no bias (`bench/parity2.py`, below).
- **Count deviates.** A block's expected count is the same in every simulated window, so its
  negative-binomial (or Poisson) pmf is tabulated once per call and drawn by Walker's alias
  method: one 64-bit uniform a draw. The tables are exact up to tails below 1e-17 of the mode's
  probability. A distribution wider than 4096 counts (or past 65536 entries in all) takes the
  gamma-Poisson draw: `rand_distr`'s gamma (Marsaglia-Tsang) and numpy's two Poisson algorithms
  (multiplication below lambda 20, Hörmann's PTRS above; numpy switches at 10).
- **Medians in f32.** Every median is a sorting network over 16 windows at once, in f32: a
  relative error of ~6e-8, far below the simulation's noise.
- Simulated windows run in parallel with rayon. Set `RAYON_NUM_THREADS` to cap the threads.

## Build and install (local)

You need a Rust toolchain (`cargo`). Install the package into the repository's `.venv`:

```bash
cd rust/tn-nullsim
uvx maturin build --release -o dist
uv pip install --python ../../.venv --reinstall dist/tn_nullsim-*.whl
```

To remove it again and use the numpy path: `uv pip uninstall --python .venv tn-nullsim`.

A plain `uv sync` is exact, so it uninstalls the package, which is not in the lockfile. `uv run`
does not uninstall it. Reinstall after a `uv sync`, or use `uv sync --inexact`.

## Checks

```bash
cargo test --release                                     # pure Rust: no libpython needed
cargo clippy --release --all-targets -- -D warnings
cargo clippy --release --all-targets --features python -- -D warnings
cargo run --release --example bench                      # ms per h, 1 and 8 threads
```

On the Python side, run `just test-calibration` with the package installed and again without it.
Both runs must pass, and no calibration bound may be loosened.

## Benchmarks and parity (`bench/`)

One h (60 blocks, 7200 windows; `hbench.py`, i7-6700, 4 cores / 8 threads, numpy and Rust
interleaved on a shared machine): numpy 59-72 ms; this kernel 3.1-3.7 ms on 1 thread (17-19x)
and 1.2-1.5 ms on 8 (48-54x). The 69ix.8 kernel took 29-39 ms and 5.9-8.0 ms.

Run from the repository root with the package installed (`bench/install.sh` builds and
installs it):

```bash
RAYON_NUM_THREADS=1 uv run python rust/tn-nullsim/bench/hbench.py   # ms per h, numpy vs Rust
uv run python rust/tn-nullsim/bench/parity2.py                      # bias test, h vs numpy
uv run python rust/tn-nullsim/bench/parity.py                       # single-seed differences
```

`parity2.py` compares the mean h over 8 numpy seeds with the mean over 24 Rust seeds at each of
96 grid points (d, the expected count, binomial or Poisson, a recurring step, prewhitening).
Each point uses its own seeds. With no bias, the 96 z-scores are about N(0, 1). `parity.py`
reuses the same seeds at every point, so its points' errors are correlated: use it to spot a
single bad point, not to judge bias.
