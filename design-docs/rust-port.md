# Rust port, one binary, and DuckDB SQL as the analysis engine: design

Backlog design from the research session of 2026-12-21. No date set ("we will get to it some
day"); implementation cards hang off the epic named in section 10. Rules from
`docs/principles.md` and `docs/telemetry-graphing-guide.md` win over this document on any
conflict. It builds on the UI layer / compute server split
(`design-docs/ui-layer-and-compute-server.md`, epic `telemetry-nerd-t2e5`), which gives the
port its natural seams.

## 1. Why

Three goals, all wanted:

- **Speed**: Python-level loops in `core/` and `analysis/`, daemon startup, and per-request
  overhead. Most heavy work already runs in native code (polars, numpy, DuckDB), so the speed
  gain is real but not the main reason.
- **Distribution**: one file to download and run, in place of `uv tool install` and a Python
  environment.
- **Maintainability**: one typed language for the daemon, and fewer separate engines (polars,
  numpy and DuckDB today).

## 2. What the daemon uses today (2026-12-21)

About 59k lines of Python in `src/` and 49k in `tests/`. The largest packages are `core/`
(19k lines) and `analysis/` (9k lines).

- **No SciPy, statsmodels or scikit-learn in the daemon.** They are only in the `analysis`
  extra, for user code in the tier-2 kernel.
- **The statistics are written by hand** on numpy and `math`. Examples: `binom_sf` in
  `analysis/stats.py` sums `math.comb`, and modules use `erfc`, `lgamma`, `log1p` and `expm1`.
- **numpy**: mostly array work: nan-aware median, mean and quantile (Weibull method in 3
  places), `cumsum`, `diff`, `searchsorted`, histograms. Heavier calls:
  - `polyfit` (6 call sites)
  - `linalg.lstsq` (`fleet.py`, `stability.py`)
  - `linalg.solve` (`spc.py`)
  - `linalg.eigh` (`fleet_clusters.py`)
  - `rfft`/`irfft` (`filters.py`)
  - `default_rng` (`stability.py`, `fleet_clusters.py`)
- **polars** is used heavily: about 470 `pl.col` calls, 53 `group_by`, 68 `.over`, rolling
  sum and median, lazy frames.
- **DuckDB** is used only in the datasets cache and store. **pyarrow** handles the exchange
  format.
- **Kernel tier**: `kernels/` launches one ipykernel per workspace (RLIMIT_AS, cgroup v2 memory
  cap, parent-death watchdog). User code reaches workspace data through `tn`, which talks to
  the daemon **only** through the run directory (Arrow IPC plus JSON, `exchange/`).

## 3. Rust equivalents

Every library has a Rust counterpart; none is missing.

| Python | Rust | Notes |
|---|---|---|
| duckdb | `duckdb` (duckdb-rs) | Mature; becomes the main engine (section 4) |
| polars | `polars` crate | Only where SQL is a poor fit; the Rust API changes between releases and compiles slowly |
| pyarrow / Arrow IPC | `arrow-rs` | Mature |
| array work on numpy | `Vec<f64>` plus iterators, or `ndarray` | Nan-aware median and quantile, including Weibull, are a few lines each |
| lstsq, solve, eigh, polyfit | `faer` (or `nalgebra`) | `polyfit` is a small least-squares fit |
| rfft / irfft | `realfft` / `rustfft` | |
| erf/erfc, lgamma, log1p, expm1 | std (`ln_1p`, `exp_m1`) plus `libm` or `statrs` | `statrs` adds binomial, normal, t and chi² |
| RNG | `rand` / `rand_pcg` | Seeded streams will **not** match numpy's PCG64 (section 7) |
| mcp | `rmcp` | |
| starlette / uvicorn, websockets | `axum`, `tokio-tungstenite` | |
| pydantic | `serde` + `schemars` | Tool input schemas come from `schemars` |
| botocore (SigV4) | `aws-sigv4` | |
| jupyter_client | `jupyter-protocol` / `runtimelib`, or ZMQ directly | Highest-risk replacement; section 5 may make it unneeded |

## 4. DuckDB SQL as the analysis engine

DuckDB is already embedded and becomes the main engine, both for agents (`run_sql`) and for
our own code.

**For agents: `run_sql`.** A new MCP tool runs read-only SQL over workspace datasets, which are
exposed as DuckDB views. It runs in-process and is safe: no file or network access, and limits
on memory, threads and time. It covers the light tier-2 work: window functions,
`quantile_cont`, `regr_slope`/`regr_intercept`, `corr`, histograms and `time_bucket`. It
returns datasets with lineage, like `run_code`. Many sessions then never need Python.

**For us: analysis written as SQL.** Where an analysis is a relational or windowed transform,
write it as SQL (as DuckDB macros or as `.sql` files built into the binary), not as
hand-written Rust or polars:

- resampling and display-bucket alignment (`timeops`, `resample`)
- rate and counter-reset handling (`born_counters`)
- group and fleet aggregates, quantiles and histograms (`fleet`, `quantiles`, `histogram`)
- rolling statistics and SPC limits (`spc`, `stability` windows)
- the joins and `.over` work that polars does today

Why:

- **Less code to port.** Many polars pipelines map almost one-to-one to SQL.
- **One engine.** The daemon's own analysis and `run_sql` run on the same engine, so an agent
  can reproduce or extend a built-in result in the same language, and tests can compare them.
- **Fewer daemon dependencies.** If SQL covers enough, the Rust daemon drops the polars crate
  (slow compiles, API churn). Polars stays in the kernel for users.
- **Language-independent.** SQL survives the Python-to-Rust move unchanged, so it can be
  written now, before any Rust exists.

**What stays in Rust** (poor fits for SQL): FFT and spectra (`spectrum`, `filters`), linear
algebra (`lstsq`, `solve`, `eigh`: `fleet`, `stability`, `spc` ARL, `fleet_clusters`),
special functions and tail probabilities (`binom_sf`, `erfc`, `lgamma`), bootstrap and RNG,
and verdict logic. These become Rust functions called on columns that SQL produced. Later they
could be registered as DuckDB scalar or table functions.

**Start now, in Python.** Moving analysis to SQL helps the current Python daemon too, and makes
the later port mostly a change of host language. Do it module by module behind the existing
unit and calibration tests (sections 7 and 8).

## 5. One binary, and the kernel tier

Tier-2 stays **CPython in a separate process**. It is not embedded in-process, and it does not
switch to JS or Lua.

- **Why Python:** `run_code` is written mostly by LLM agents, and tier-2 is useful because they
  write good numpy, polars, scipy and statsmodels code. Lua (`mlua`) and JS (`deno_core`,
  `boa`, QuickJS) embed easily but have almost no data-science libraries.
- **Why out of process:** an embedded CPython would lose what `kernels/` guarantees today:
  per-kernel memory caps (RLIMIT_AS plus cgroup), a kernel that can crash or run out of memory
  without taking the daemon down, parent-death cleanup, and no GIL contention with the server.
  Also, numpy, polars and scipy are compiled extensions that cannot be linked into one static
  binary (PyOxidizer tried and is no longer maintained).

Packaging:

- The daemon is one Rust binary. Tier 1 and `run_sql` need no Python.
- The **tier-2 runtime** is a python-build-standalone interpreter plus locked wheels (numpy,
  polars, pyarrow, ipykernel, the `analysis` extra) plus the small `tn` package (`tn.py` and
  `exchange/`, about 1.2k lines). Two builds:
  - **default**: fetched and checksum-checked the first time `run_code` is used, into the
    cache directory.
  - **`-full`**: the runtime is appended to the binary and unpacked on first use, for offline
    and air-gapped installs. This mirrors today's `-full` image. Size is roughly 150–250 MB.
- The daemon still spawns the kernel as a subprocess. The cgroup and watchdog logic in
  `kernels/launch.py` and `kernels/cgroups.py` moves to Rust, which runs it between fork and
  exec. The run-directory exchange stays the contract between daemon and kernel.
- Kernel protocol: keep ipykernel and speak the Jupyter protocol from Rust, **or** replace it
  with a small exec loop inside the bundled Python that reads requests on a pipe. The second
  is simpler and removes the ZMQ dependency; decide when this work starts.

## 6. Seams and order

The split (`telemetry-nerd-t2e5`) already separates the UI layer from the compute server. The
port follows the same seams, and each step ships alone:

1. **`run_sql`** on the current Python daemon. Useful now; independent of the port.
2. **Analysis to SQL**, module by module, in Python, behind parity and calibration tests.
3. **Rust daemon skeleton**: MCP, HTTP, websocket channel, sources, the exchange format, and
   DuckDB datasets. During the move the remaining Python analysis runs as a subprocess
   (or through PyO3); tier-2 keeps launching the existing Python kernel.
4. **Port the rest of `analysis/` and `core/` to Rust**: what remains after SQL, i.e. linear
   algebra, FFT, special functions, verdicts, and the panel and model logic.
5. **Tier-2 runtime packaging** (section 5) and the kernel launcher in Rust; retire the
   uv-based install.
6. **Line and CI**: Rust toolchain in `Dockerfile.line` and `just ci`, release workflow builds
   the binaries. These files are gemba-gated (`docs/line.md`), so this needs gemba sign-off
   **before** step 3 can land on the line.

## 7. Numeric parity

The calibration suite (`-m calibration`: false-alarm rates, interval coverage, power) is the
gate. CLAUDE.md forbids loosening a calibration bound, so every difference must be explained,
not tolerated.

- **Parity harness:** run the Python and the new implementation (SQL or Rust) on the same
  inputs, including the `tests/unit/*_sim.py` simulators, and compare within stated
  tolerances. It runs per module while that module is being moved.
- **Known sources of drift:**
  - summation order (SQL aggregates and parallel reductions are not ordered like numpy)
  - `polyfit` and least-squares conditioning
  - quantile interpolation: Weibull must match exactly; DuckDB's `quantile_cont` is not
    Weibull, so it needs a macro or a Rust function
  - NaN versus NULL semantics in SQL
  - RNG streams (below)
- **RNG:** numpy's PCG64 stream cannot be reproduced cheaply. Tests that pin seeded outputs
  are re-pinned; calibration rates must still pass.

## 8. Tests

- Unit tests that check behaviour through the MCP and HTTP surface can keep running against
  the Rust daemon as black-box tests; that part of the Python test suite can stay.
- Tests that call `analysis` functions directly are ported along with each module, or turned
  into parity cases.
- e2e (Playwright on `promfixture`) and integration (VictoriaMetrics containers) already talk
  to the daemon over the wire and should carry over with little change.

## 9. Risks and open questions

- **Size:** about 108k lines of code and tests. Steps 1 and 2 reduce what has to be rewritten
  later, and keep the product shippable throughout.
- **Jupyter protocol from Rust**: least mature replacement; section 5's exec loop may avoid it.
- **Rust polars**: avoided where SQL covers the need; if it is still required, pin a version
  and accept build times.
- **Build times on the line**: Rust plus DuckDB plus possibly polars; needs caching in the line
  image.
- **Windows and macOS**: the cgroup logic is Linux-only today; the RLIMIT and watchdog paths
  must stay portable.
- **Open**: how far SQL can go before it hurts readability; keep ipykernel or use an exec loop;
  where the `-full` runtime lives (appended to the binary or a sidecar file).

## 10. Tracking

Epic `telemetry-nerd-69ix`, label `rust-port`, backlog priority. One child card per step in
section 6.

The first kernel is `rust/tn-nullsim` (69ix.8). It is the verdict episode stage's count null
(`CountNull` in `analysis/verdicts.py`), a standalone PyO3 crate. Python uses it when it is
installed and otherwise falls back to the numpy path. It is not a dependency, and it stays off
the line until 69ix.3. See its README for how to build it and how it differs from numpy
(section 7: the RNG stream).
