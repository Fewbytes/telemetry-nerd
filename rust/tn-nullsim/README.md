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
  simulation's own noise: over a grid of 96 inputs, the difference has no bias and the spread
  expected for two independent draws (see bead 69ix.8).
- **Poisson deviates.** The crate uses numpy's two algorithms: multiplication for small
  lambda, and Hörmann's PTRS for large lambda. It switches between them at lambda 20, where
  numpy switches at 10, because 20 is where their costs cross on x86-64. Gamma deviates come
  from `rand_distr` (Marsaglia-Tsang).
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
cargo run --release --example bench                      # ns per Poisson draw, ms per h
```

On the Python side, run `just test-calibration` with the package installed and again without it.
Both runs must pass, and no calibration bound may be loosened.
