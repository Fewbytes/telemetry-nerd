# Rust daemon and Python compute: design and phased plan

Card: epic `telemetry-nerd-69ix` (label `rust-port`). User decision of 2026-12-24. Design only:
no product code lands with this document. Rules from `docs/principles.md`,
`docs/telemetry-graphing-guide.md` and the UI-layer contract
(`design-docs/ui-layer-and-compute-server.md`) win over this document on any conflict.
Vocabulary: `docs/glossary.md`.

This document replaces two earlier plans where they disagree:

- `design-docs/rust-port.md` section 6 put the remaining Python analysis behind the Rust
  daemon "as a subprocess or through PyO3" without saying how. This document says how.
- `design-docs/ui-layer-and-compute-server.md` section 9 item 5 (card `t2e5.8`) put the
  dataset store, the tier-2 kernel and retro behind the compute server. Under the decision
  below they move into the Rust daemon instead, and the compute process holds models only.

## 0. The decision

The Rust binary becomes the daemon. It does everything except models and the analysis core:

- MCP (stdio bridge and streamable HTTP), every MCP tool, the HTTP API, the websocket channels
- DuckDB datasets, the series cache and the dataset store; SQLite `workspace.db` and `catalog.db`
- sources (PromQL, Elasticsearch/OpenSearch, Grafana proxy, Kibana discovery, OAuth, SigV4)
- catalog, learning, retro, workspaces, events, presence, exchange and run directories
- launching tier-2 kernels

The models and the analysis core run in a separate **Python compute process**. Python is
needed only when a model runs, and for tier-2. A later phase ports the models (`69ix.5`), and
then Python is needed only for tier-2.

We never download Python. When a tool needs compute and Python or the compute package is
missing, the tool result tells Claude to ask the user. The user, or Claude with the user's
permission, installs Python and runs `uv tool install` (section 5). The container image ships
everything. No Windows. No backwards compatibility: one release switches.

## 1. Inventory

Counted on `bb99954`: 66,316 lines of Python in `src/telemetry_nerd`. Each module is in one of
five classes:

| Class | Meaning |
|---|---|
| **Rust** | Ported to the Rust daemon, then deleted from Python at the switch |
| **Python compute** | Stays Python. It becomes the compute package |
| **Both** | Ported to Rust (the daemon needs it without Python) **and** kept in the compute package (compute code imports it). The Python copy goes away with the model port. Parity is tested (section 6) |
| **Dev** | Stays Python as dev or test tooling. Not part of the binary and not installed for users |
| **Kernel** | Stays Python and runs inside the tier-2 kernel (`tn`) |

### 1.1 Totals

| Side | Lines | Share |
|---|---:|---:|
| Rust daemon (port) | 40,922 | 62% |
| Both (port, keep a Python copy until the model port) | 4,676 | 7% |
| Python compute (stays) | 15,743 | 24% |
| Dev tooling (stays Python, not shipped) | 4,580 | 7% |
| Kernel-side `tn` (stays Python) | 395 | 0.6% |

So about **45.6k lines are written in Rust** (Rust plus Both). The compute package is about
**20.8k lines** (Python compute plus Both plus kernel). It adds roughly 1.5k lines of new glue:
the RPC server, the request handlers, and a read-only dataset view over Arrow IPC files. The
script that made these counts classifies at the level of functions for the split modules
(section 1.3). Rerun it when the classification changes.

### 1.2 Packages

| Package | Lines | Class | Notes |
|---|---:|---|---|
| `mcp/` (`server.py`, `shapes.py`) | 3,654 | Rust | Tool layer, argument shapes. Tool texts move to files (section 4.3) |
| `api/` | 1,161 | Rust | Every route in `api/app.py`. Compute-backed routes call the compute client |
| `bridge/`, `channel/` | 648 | Rust | Most of it is already in `rust/tn-shell` (stdio bridge, `/ws/bridge` relay, hooks) |
| `datasets/` | 1,245 | Rust | DuckDB store and cache, one connection per thread (section 3.5) |
| `sources/` | 5,199 | Rust, except `replay.py` (79 lines, Dev) | `promql`, `elasticsearch`, `esquery`, `semantics`, `oauth`, `grafana`, `kibana`, `observed`, `inflight`, `sigv4`, `registry`, `public`, `spec`, `presets`, `gate`, `base`. `replay.py` records httpx fixtures and stays for the Python test harness |
| `catalog/` | 4,941 | Rust | SQLite `catalog.db`, packs, families, rules, binding suggestions, context YAML |
| `workspace/` | 2,278 | Rust | SQLite `workspace.db`, objects, graph, sweep, panel-data store |
| `retro/` | 398 | Rust | Lessons and proposals |
| `charts/` | 2,166 | Rust | Spec validator, units, y views, cautious drawing, series cut, mergeability |
| `exchange/run.py` | 573 | Rust | Daemon side of the run directory: prepare, ingest, GC |
| `exchange/fmt.py`, `tables.py` | 957 | Both | The daemon validates outputs. `tn` in the kernel and the compute process read and write the same format |
| `kernels/` (`manager`, `launch`, `cgroups`) | 964 | Rust | Launcher: RLIMIT_AS, cgroup v2, parent-death watchdog |
| `kernels/runtime.py`, `tn.py` | 395 | Kernel | Run inside the kernel |
| `model/` | 2,481 | Both (2,268); Rust only: `fanout`, `discovery`, `member_gaps` (213) | `time`, `series`, `calendar`, `caveats`, `bucket_state`, `companions`, `distribution`, `jsonsafe`, `errors` are imported by compute code |
| `cli.py`, `config.py`, `daemon.py`, `sqlite_db.py` | 755 | Rust | CLI: `serve`, `bridge`, `hook ensure`, `hook pending`, `compute status`, `version` |
| `devtools/` | 2,714 | Dev | `promfixture` (the e2e PromQL fixture source), `queue_sim`, `synthetic`, `workshop_*`. It keeps working as a separate Python server that the Rust daemon queries over HTTP |
| `evals/` | 1,787 | Dev | Drives a live daemon over MCP. Works unchanged against the binary |
| `analysis/` | 12,053 | see 1.4 | |
| `core/` | 21,941 | see 1.3 | |

### 1.3 `core/`: module by module, with the seams

`core/` mixes three things: orchestration (fetch, store, log), payload building (render core,
MCP shapes), and calls into analysis. The rule for the seam is the one the code already almost
follows:

> **The `async` half fetches. The sync half computes.** Every ops class has `async`
> `fetch*`/`check`/`ensure` methods that call `query`, `query_distribution` or a source. These
> are daemon work. Its sync `run`/`summary`/`panel` methods take dataset ids and return JSON.
> These are compute calls.

The daemon prefetches every dataset a compute call needs, then calls compute with handles. So
the compute process never calls back into the daemon for data (section 2.6).

**Rust (whole module):** `workspace_service` (2,463), `workspaces`, `events`, `presence`,
`consumer`, `bootstrap`, `wire`, `claim_scope`, `evidence_discipline`, `entity_ops`,
`retro_ops`, `card_payload`, `coverage_check`, `series_interval`, `tables`, `code_ops`,
`code_outputs`, `inline_series`, `plot_table`, `plot_csv`, `metric_set`, `bucket_heatmap`,
`sample_bar`, `sample_cumulative`, `sample_heatmap`, `sample_histogram`, `cause_hint`,
`uncertainty` (`mark_statistics` runs in the daemon on every compute result), `littles_compact`,
`summary` (the `query` summary), `panel_compute` (the seam itself), `binding_view` (PromQL
plans; `error_ratio` uses `wilson`), `binding_ops`.

**Python compute (whole module):** `fleet_payloads` (126).

**Split modules** (lines Rust / Python):

| Module | Rust | Python | Rust side | Python side |
|---|---:|---:|---|---|
| `service.py` | 3,327 | 74 | Everything: orchestration of every tool, `query`, `show*`, `plot_*`, `panel_data`/`_panel_payload` render core, `filter` (stores the output dataset), `fraction_over`, `scan_metrics`, `split_outcome`, `_seasonal_centre`, `ensure_reference` | `_profile_reference` (hourly means against the profile: `hourly_means`, `matched_hours`) becomes the compute call `profile.reference` |
| `panel_payloads.py` | 339 | 194 | `state_payload`, `rug_payload`, `column_states`, `series_labels`, `series_payload`, `histogram_panel_data`, `heatmap_panel_data`, `index_payload`, `limit_payload`, `ghost_payload`, `without_data`, `empty_window` | `marginal_payload`, `_profile_marginal`, `reference_series`, `signal_payload`, `normal_payload` (the compute features) |
| `profiles.py` | 424 | 206 | `profile_target`, `es_profile_target`, `ProfileService.target/_load/cached/by_id/ensure/request/_link_catalog`, the store and the history fetch, `OperatingProfile.summary` | `ProfileService._compute` (the statistics, `analysis.profile`), `hourly`, `seasonal_excluding`, `counts_excluding`, `SeasonalShapes` |
| `series_diagnostics.py` | 272 | 944 | `fetch_sibling`, `fetch_history`, `fetch_ratio`, `fetch_reference`, `sibling_of`, `history_of`, `ratio_of`, `remember`/`last_reference`, `default_baseline`, `resolve_baseline`, `reference_*`, `history_steps`, `window_hint`, `future_range` | `run`, `summary`, `panel`, `_series_summary`, `_spc_summary`, `_count_wire`, `_departure_wire`, `_condition_wire`, `absent_as_zero`, `wants_history`, `longer_baseline` |
| `seasonal_ops.py` | 101 | 368 | `check`, `fetch`, `last_config`, `requested_schemes`, `seasonal_hint` | `run`, `summary`, `panel`, `_values`, `_shifts`, `_series`, `label` |
| `seasonal_dist_ops.py` | 161 | 165 | `compare` up to and including its fetches, `applies`, `draw`, `draw_text` | the comparison after the fetch (`_hists`, `_series`, the `TailComparison` call): new compute call `seasonal_dist.compare` |
| `littles_ops.py` | 606 | 1,210 | `check` (plans, ES roles, scrape probe, grid interval, all fetches), `_roles`, `_exprs`, `_windows`, `_by_mapping`, `_es_*`, `native_histogram`, `_unit`, `last_config` | `run`, `summary`, `panel`, `_grouped`, `_assumptions`, the wire and text helpers |
| `verdict_ops.py` | 261 | 940 | `verdict` (resolves the binding, plans, `_fetch_now`, `_fetch_refs`), `_scheme`, `_littles`, `_annotate` | `_input`, `_values`, `_ratio_counts`, `_hist`, `_wire`, `_summary`, `_models_wire`, `_episodes_wire`, ... |
| `signal_ops.py` | 49 | 566 | `check`, `born`, `born_ratio`, `ratio_hint`, `same_grid`, `human_period` | `_prepare`, `spectrum_of`, `spectrum_summary`, `filter`, `spectrum_panel`, `spectrogram_panel` |
| `fleet_ops.py` | 16 | 982 | `check`, `last_config`, `member_names` | everything else |

The in-memory `_last` maps (`SeriesDiagnostics._last`, `SeasonalOps._last`, `FleetOps._last`,
`LittlesOps._last`) hold the configuration of the last call that `show` copies into a panel
spec. They move to the daemon. **The compute process holds no state between requests**, only
caches keyed by immutable dataset ids.

### 1.4 `analysis/`

| Class | Modules (lines) |
|---|---|
| **Rust only** (634) | `histogram` (247: query results to distribution rows), `samples` (184: catalog learning), `outcome` (87: `split_outcome`), `reference` (46), `timeops` (43), `quantile` (27) |
| **Both** (1,451) | `exprkind` (408), `born_counters` (344), `distlod` (186), `resample` (175: LOD), `sources` (115: vocabulary of sources of variation), `fraction` (72: `fraction_over`, `wilson`), `quantiles` (72), `mergekind` (63), `conditions` (16) |
| **Python compute** (9,968) | `diagnostics`, `verdicts`, `littles`, `fleet`, `fleet_clusters`, `seasonal`, `seasonal_dist`, `stability`, `spc`, `profile`, `profile_reference`, `exact_level`, `excursion`, `count_chart`, `stats`, `spectrum`, `filters`, `autocorr`, `marginal` |

`fraction_over` is in the daemon on purpose. It counts histogram buckets and gives a Wilson
interval: a statistic, but no model and no RNG. It needs no Python, the same as
`query_distribution`.

## 2. The compute interface

### 2.1 Transport

- **JSON-RPC 2.0, newline-delimited, over a Unix socketpair.** The daemon creates the pair
  and passes one end to the child as fd 3 (`TN_COMPUTE_FD=3`). The child's stdout and stderr go
  to `<data_dir>/compute.log`.
  - Not stdio: numpy, polars and library warnings write to stdout and would corrupt the
    stream.
  - Not a named socket: a socketpair needs no path, no permissions and no authentication, and
    it closes when either side dies.
- **Debug mode.** For a debugger, `telemetry-nerd-compute serve --listen unix:/path` can be
  started by hand, and the daemon attaches to it with `TN_COMPUTE_ATTACH=unix:/path`.
- **Messages are bidirectional** (as in LSP):
  - daemon to compute: requests;
  - compute to daemon: notifications (`$/progress`, `$/log`) and, only as an escape hatch, the
    requests in section 2.6.
- **Bulk data never travels on the socket.** It goes through files (section 3). JSON carries
  parameters, inline facts and results. A panel payload can be a few MB of JSON, the same as the
  HTTP payload today.

### 2.2 Lifecycle

- **Spawned on demand** by the first compute call. Optional prewarm: when compute is installed,
  the daemon spawns one worker after the first `query` of a session, because a session that
  queries usually analyzes. Importing numpy, polars and the package costs 1 to 2 s.
- **Kept warm**, with an idle timeout (default 15 min, `TN_COMPUTE_IDLE`). The last worker
  then exits to free memory (about 150 to 200 MB RSS per worker).
- **Restarted after a crash.** A worker that exits fails its in-flight request with
  `compute_unavailable` / `reason: crashed`, and the message carries the tail of `compute.log`.
  The next request spawns a new worker. Three crashes in 60 s mark compute `crash_loop` for 60 s
  (same error, said so).
- **Resource limits**, applied in Rust between fork and exec, with the same code as the kernel
  launcher (`kernels/launch.py`, `kernels/cgroups.py` ported):
  - RLIMIT_AS (`TN_COMPUTE_MEM`, default 4 GiB per worker);
  - a cgroup v2 memory cap where available;
  - `PR_SET_PDEATHSIG` on Linux, socket EOF otherwise;
  - thread caps in the environment: `OMP_NUM_THREADS`, `OPENBLAS_NUM_THREADS`,
    `POLARS_MAX_THREADS`, `RAYON_NUM_THREADS` (covers `69ix.15`).
- **Per-request deadline.** Default 120 s. A tool may set a longer one (`binding_verdict`,
  `check_littles_law`). On the deadline the worker is killed (SIGKILL) and respawned: CPU-bound
  numpy cannot be interrupted cooperatively.

### 2.3 Concurrency

- **A pool of single-threaded workers.** Each worker handles one request at a time.
  - Default size: `TN_COMPUTE_WORKERS` = min(2, CPUs / 2).
  - Requests go to an idle worker, or wait in one FIFO queue.
  - One request per process means no thread-safety questions in the Python code. Cancel and
    timeout are clean, because killing the worker kills only that request.
- **Why not threads inside one process:** the GIL. Analyses are numpy-heavy, but large parts of
  `core/*_ops` are Python loops.
- **UI panel refreshes and MCP calls share the pool.** A panel whose compute feature is still
  running is served its render core at once, with the compute layer marked `pending`, and it
  refreshes over `/ws` when the result arrives. A panel never waits on a model.

### 2.4 Cancellation

- An MCP `notifications/cancelled` from the client, or a closed HTTP request for a panel, sends
  `$/cancelRequest {id}` to the worker.
- The handler checks a cancel flag at safe points (between series and between cycles), and
  `raise Cancelled` returns `{"error": {"code": -32800}}`.
- A worker that does not answer within 2 s of the cancel is killed and respawned.

### 2.5 Handshake and versioning

- On spawn, the worker sends `hello` before anything else:

  ```json
  {"jsonrpc": "2.0", "method": "hello", "params": {
    "protocol": 1, "package": "telemetry-nerd-compute", "version": "0.3.0",
    "commit": "bb99954", "schema": "sha256:…", "methods": ["diagnostics.summary", "…"],
    "python": "3.14.2", "numpy": "2.5.3", "polars": "1.44.2", "tier2": true}}
  ```

- **`schema`** is the hash of the protocol JSON Schema (section 4.4), built into both sides.
- **The daemon accepts a worker only when**:
  - `protocol` is equal, and
  - for a release build, `version` equals the daemon's version; for a `-dev` build, `schema`
    is equal.

  Results depend on model code, not only on its signature. A release therefore pins the exact
  compute version it was tested with.
- **A mismatch fails every compute call** with `compute_unavailable` / `reason:
  version_mismatch`, naming both versions and the install command for the matching one. The
  worker is not used.
- **The cheap probe.** `telemetry-nerd-compute --version --json` imports no numpy and prints
  the same fields, so the daemon can tell installed, missing and mismatched apart in ~50 ms
  (section 5.2).

### 2.6 Request and response shape

```json
{"jsonrpc": "2.0", "id": 41, "method": "diagnostics.summary", "params": {
  "inputs": {"d7f3": {"dir": "/data/compute/inputs/d7f3"},
             "d7f4": {"dir": "/data/compute/inputs/d7f4"}},
  "out_dir": "/data/compute/req/41/out",
  "now_ms": 1766582400000,
  "args": {"dataset": "d7f3", "baseline_start_ms": null, "baseline_end_ms": null,
           "sibling": "d7f4", "history": null, "ratio": null,
           "profile": {"id": "pr12", "json": {"…": "…"}, "hourly": "pr12h"},
           "facts": {"unit": "seconds", "type": "gauge"}}}}
```

```json
{"jsonrpc": "2.0", "id": 41, "result": {
  "value": {"series": ["…"], "caveats": ["…"]},
  "outputs": [{"name": "filtered", "dir": "/data/compute/req/41/out/filtered"}],
  "notes": []}}
```

- **`inputs`** are dataset handles that the daemon has already exported (section 3). Each
  directory holds the tier-2 exchange format: `meta.json` plus `rows`/`series`/`columns`
  Arrow IPC files.
- **`args.profile`**: an operating profile travels as its stored JSON, and its hourly history
  as one more input handle.
- **`args.facts`**: catalog facts that the sync half used to look up through a callable (`facts`
  in `SignalOps` and `FleetOps`) are resolved by the daemon and passed inline.
- **`outputs`** are datasets written by compute in the exchange format, for example the
  filtered series or a profile's hourly table. The daemon ingests them with the same code as a
  tier-2 run (`normalize_output_meta`, `check_columns`): it stores them, logs
  `dataset.created`, then deletes the request directory.
- **The daemon post-processes every result**, as the Python service does today:
  - `mark_statistics` records each statistic and adds the input-uncertainty caveats;
  - hints are added (`seasonal_hint`, `_analyze_hint`).
- **Errors** carry `data.kind`:
  - `refused`: a `ValueError` whose text is a refusal Claude must read. The text is passed
    through verbatim as the tool error, exactly as today.
  - `not_found`
  - `cancelled`
  - `internal`: a traceback goes to `compute.log`, and Claude gets `crash_message`'s wording.
- **Callbacks (escape hatch).** The protocol allows `daemon.dataset {handle}`: export on
  demand and return its directory. P1 (section 7) must leave **zero** callbacks in the
  mainline. Any that remain are listed in the P1 card and removed before P5.

### 2.7 Every compute call

Derived from the MCP tools (`mcp/server.py`) and HTTP routes (`api/app.py`) that reach
`analysis/` today. "Prefetch" is what the daemon fetches before the call.

| Method | Called by | Prefetch (daemon) | Inputs | Output |
|---|---|---|---|---|
| `panel.analysis` | `/api/panels/{id}/data` and the `show` answer for marks `spc`, `fleet`, `seasonal`, `littles`, `spectrum`, `spectrogram` | the panel's datasets; for `spc`, the reference, sibling, history and ratio datasets and the profile; for `seasonal`, the cycle datasets; for `littles`, the role datasets | mark, layer config (windows, `spc`, `fleet`, `seasonal`, `littles`, period bounds, `segment_ms`, `overlap`), `width_px` | panel payload JSON |
| `panel.filter` | `/api/panels/{id}/data`, filter panels | the panel's datasets | spec, labels, `width_px` | payload |
| `panel.marginal` | `/api/panels/{id}/data`, `/api/panels/{id}/marginal`, `show_marginal` | the current and reference datasets (`ensure_reference`) | spec, reference | payload or null |
| `panel.normal` | `/api/panels/{id}/data`, `/api/panels/{id}/overlays`, `set_overlays`, `show(compute=["normal"])` | none (the profile comes from the store) | profile JSON, the render-core series, `step_ms`, `window` | band payload |
| `spectrum.summary` | `spectrum` | the dataset | `top`, `min_period_ms`, `max_period_ms`, facts | summary with statistics |
| `diagnostics.summary` | `analyze` (both paths), `_seasonal_centre` reruns | the dataset; sibling, ratio and history (`fetch_*`); the reference windows (`fetch_reference`); the profile (`profiles.ensure` with bounded wait) | baseline or `ref`, `now_ms`, profile, facts | summary |
| `seasonal.summary` | `compare_seasonal` (plain series) | the cycle datasets (`SeasonalOps.fetch`) | the config from the fetch, `tz` | summary |
| `seasonal_dist.compare` | `compare_seasonal` (latency) | the now and cycle distribution datasets | cycles, `tz`, exclude, threshold | comparison, histogram dataset ids |
| `fleet.summary` | `fleet` | the dataset | `by`, `scale`, `normalise`, `band_window`, facts | summary (the daemon records the config for `show`) |
| `signal.filter` | `filter` | the dataset | `FilterSpec` (kind, period_ms, period_hi_ms), reason | summary plus one output dataset (rows, series, `derived`) |
| `littles.summary` | `check_littles_law`, `show_binding` (Little's law role) | the arrival, latency and concurrency datasets and the grid (`LittlesOps.check`) | config | result (compacted by the daemon with `littles_compact`; statistics recorded) |
| `verdict.judge` | `binding_verdict` | the now and reference datasets per role (`_fetch_now`, `_fetch_refs`), plans, scheme | binding, roles, alpha, the grid | verdict wire (the daemon annotates) |
| `profile.compute` | `operating_profile`, `analyze` (seasonal centre), `/api/panels/{id}/y-context`, `/api/panels/{id}/card`, background auto-profile | the long-range history dataset (`ProfileService.ensure`, through the cache) | target (expr, `step_ms`, query window), `tz` | profile JSON (the daemon stores it in `workspace.db`) plus the hourly output table |
| `profile.reference` | `show_marginal(reference=profile)`, `suggest_y_view` with a profile reference | the current dataset; the profile and its hourly table | — | one output dataset (the daemon stores it with `derived.op = profile_reference`) and a label |
| `hello`, `ping`, `shutdown`, `$/cancelRequest`, `$/progress`, `$/log` | lifecycle | | | |

Fourteen model methods. Everything else (`query`, `query_distribution`, `fraction_over`,
`split_outcome`, `show` render core, catalog, learning, sources, workspaces, findings,
hypotheses, tier-2 orchestration) is daemon-only.

## 3. Data handoff

### 3.1 The constraint

A DuckDB file is opened read-write by one process only. Other processes can open it read-only
only while no process holds it read-write. The daemon holds `series.duckdb` read-write for its
whole life. So "Python reads from DuckDB" cannot mean opening the daemon's file. The compute
process opens **no** daemon database, DuckDB or SQLite.

### 3.2 Options, measured

Measured on this box (8 cores, Linux 6.12, scratch on tmpfs, hot page cache, load ~0.7).
Python DuckDB 2.x and polars stood in for the Rust side: duckdb-rs is the same C++ engine, and
arrow-rs writes the same bytes. The rows have the `dataset_rows` shape (`ts_ms`, `series_id`,
`avg`, `min`, `max`, `count`; 100 series). Median of 5, in ms.

| Rows | DuckDB query to Arrow (paid by every option) | IPC write | IPC read, mmap | IPC size | IPC+LZ4 write / read | IPC stream over socket (write, send, read) | Parquet zstd write / read | Parquet size | Separate DuckDB file write / read |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1k | 1.7 | 0.7 | 0.1 | 0.1 MB | 0.4 / 0.1 | 0.3 | 0.6 / 0.9 | 0.03 MB | 3.2 / 17.2 |
| 100k | 13.4 | 2.4 | 0.1 | 5.6 MB | 5.4 / 3.7 | 15.3 | 5.2 / 4.5 | 2.4 MB | 42.9 / 25.7 |
| 1M | 46.3 | 23.8 | 1.1 | 56 MB | 17.7 / 47.9 | 83.5 | 30.2 / 12.3 | 23.5 MB | 61.2 / 56.7 |
| 10M | 658 | 223 | 12.2 | 560 MB | 131 / 430 | 1,114 | 297 / 109 | 235 MB | 655 / 438 |

The mmap read is close to free because it maps the pages; the analysis then touches them. The
script is in the P1 card's notes, to rerun with duckdb-rs in P5.

### 3.3 Recommendation: Arrow IPC files, cached per dataset

- **The exchange format is the handoff.** The daemon exports an input dataset once into
  `<data_dir>/compute/inputs/<dataset_id>/`, in the tier-2 exchange format (`meta.json`
  `version` from `exchange/fmt.py`; uncompressed Arrow IPC files `rows`, `series`, `columns`).
  Compute reads it with `pl.read_ipc(path, memory_map=True)`, which is today's
  `exchange.tables.read_ipc`.
- **Datasets are immutable, so the export is a cache.** A dataset is exported on its first
  compute use and reused by every later call: panel refreshes, reruns, other workers. Workers
  share the pages through the page cache.
  - Written atomically (temp dir, then rename).
  - Deleted with its dataset (`DatasetStore.delete`, workspace delete).
  - LRU-trimmed above `TN_COMPUTE_CACHE` (default 2 GiB).
- **Outputs go the other way, in the same format.** They go into `<data_dir>/compute/req/<id>/out/`
  and are ingested like a tier-2 run. One format, one validator, one ingest path for tier-2 and
  compute.
- **Strings.** arrow-rs must write `series_id` and `labels` as `Utf8View`, the polars layout
  that `read_ipc` maps without a copy (`exchange/tables.py` already does this). A plain `Utf8`
  column costs one conversion. Small, but test it.

Why this and not the others:

- **Cost.** At 1M rows the export is 24 ms on top of the 46 ms DuckDB scan, which every option
  pays, and the read is 1 ms. On a cache hit both are 0. At 10M rows (above any query limit
  today) the write is 0.2 s and the read 12 ms.
- **IPC streamed over the socket**: 3.5x the cost at 1M rows, a full copy into each worker, no
  reuse across calls or workers, and it blocks the control channel while it streams.
- **Parquet**: 2.4x smaller, but 30 ms to write and 12 ms to decode on every read, with no
  mmap. Keep it in reserve as a spill format if disk size becomes the problem.
- **LZ4 IPC**: decoding (48 ms at 1M) cancels the gain.
- **A separate DuckDB file per dataset**: 2 to 10 times slower on both sides, and it would keep
  DuckDB as a compute dependency for this alone.

### 3.4 Where the scratch lives

`<data_dir>/compute/` by default: one volume in the container, and survival across restarts
for the input cache. `TN_COMPUTE_SCRATCH` moves it, for example to `/dev/shm`. Nothing is
fsynced. A crash leaves `req/` directories, which the daemon deletes at startup.

### 3.5 Threads and connections in the daemon

The rule stays: one DuckDB or SQLite connection per thread, never shared, with or without a
lock (`datasets/db.py: ThreadConnections`, `sqlite_db.py`).

- In Rust, every DuckDB call runs on a blocking thread (`tokio::task::spawn_blocking`). A
  `thread_local!` holds a `duckdb::Connection` made by `try_clone()` of the root connection, as
  `ThreadConnections` does with `cursor()`. The same holds for `rusqlite`.
- The export runs on such a thread: `query_arrow`, then an IPC `FileWriter`.
- Async tasks never hold a connection across an `.await`.
- The write-conflict retry (`write`, `CONFLICT_RETRIES`) is ported as is.

## 4. Rust crate layout

### 4.1 One cargo workspace under `rust/`

`tn-shell` grows into the daemon; no second front is built. The crates share one
`Cargo.lock` and one target dir. `tn-nullsim` (PyO3) stays its own crate in the same workspace
and serves the compute package until the model port.

| Crate | Contents | From |
|---|---|---|
| `tn-daemon` (bin `telemetry-nerd`) | `main`, CLI (`serve`, `bridge`, `hook ensure`, `hook pending`, `compute status`, `version`), settings, `daemon.lock`/`daemon.json`, the bootstrap | `tn-shell` (`daemon.rs`, `settings.rs`, `hooks.rs`), `cli.py`, `config.py`, `daemon.py`, `core/bootstrap.py` |
| `tn-model` | time, series, calendar, caveats, `bucket_state`, companions, distribution, `exprkind`, `mergekind`, `resample`/LOD, `born_counters`, `distlod`, `quantiles`, `fraction`, `sources` (vocabulary) | `model/`, the Both part of `analysis/` |
| `tn-store` | DuckDB datasets, cache, statistics; SQLite `workspace.db`, `catalog.db`, events; the compute input export | `datasets/`, `workspace/db`, `catalog/db`, `sqlite_db.py` |
| `tn-sources` | PromQL, ES/OpenSearch (`esquery`), Grafana, Kibana, OAuth, SigV4, semantics, observed, inflight, registry, public sources | `sources/` |
| `tn-app` | the service (orchestration), workspace service, catalog, retro, charts, panel render core, binding plans, learning (`samples`) | `core/` Rust part, `catalog/`, `workspace/`, `retro/`, `charts/` |
| `tn-mcp` | tool registry, input structs, tool texts, MCP shapes | `mcp/` |
| `tn-api` | axum routes, `/ws`, `/ws/bridge`, static UI | `api/`, `bridge/`, `channel/`, `tn-shell` relay code |
| `tn-compute` | protocol types (serde + schemars), the worker pool, spawn and limits, handshake, the probe | new |
| `tn-kernels` | launcher (rlimit, cgroup v2, watchdog), run directories, exchange prepare and ingest | `kernels/`, `exchange/run.py` |
| `tn-nullsim` | unchanged | |

### 4.2 Crate choices

- **`rmcp` 3.x** (already in `tn-shell`): server over stdio and streamable HTTP, `#[tool]`
  routing, `notifications/cancelled`, progress. (Claude Code channels are dropped, section 7.3:
  no experimental `claude/channel` capability is needed, and `69ix.28` is moot.)
- **`axum` 0.8 + `tower-http`** for the API and websockets (already in `tn-shell`). The UI is
  embedded in the binary (`rust-embed`), so one file serves it; `--ui-dir` still overrides.
- **`duckdb` (duckdb-rs), `bundled`**, with its re-exported `arrow` for IPC. The DuckDB crate
  version is pinned to the engine version the Python daemon used at the switch (section 7,
  data at the switch).
- **`rusqlite`, `bundled`**, for `workspace.db` and `catalog.db`.
- **`reqwest` with `rustls`** (webpki and native roots): sources need TLS. `tn-shell` has none
  today (`69ix.20`), and that changes here.
- **`aws-sigv4`** with `aws-config` for the credential chain (env, shared files, IMDS/ECS),
  behind a feature so the default build stays small if the chain proves heavy.
- **`serde`/`serde_json`** (`preserve_order`, already required for `plot_data`), **`schemars`
  1.x** for tool input schemas and the compute protocol schema.
- **`jiff`** for time zones and calendar steps. **`toml`** for `sources.toml`. A maintained
  YAML crate for catalog context packs (`serde_norway` or `saphyr`). **`regex`**.
- **`mimalloc`** as the global allocator (musl's malloc is slow, `69ix.20`). **`tracing`**.
- **No polars crate.** Relational and windowed work is DuckDB SQL (`rust-port.md` section 4).
  Column work uses arrow arrays and `Vec<f64>`.

### 4.3 Tool schemas and texts: single source in Rust

- **Schemas.** Today the schema comes from Python signatures and pydantic, and the description
  from each tool's docstring: 1,083 docstring lines plus `INSTRUCTIONS`. After the move:
  - each tool's input is a Rust struct deriving `JsonSchema`;
  - parameter descriptions are `///` doc comments on its fields (schemars turns them into
    `description`);
  - unknown arguments are refused as today (`_forbid_unknown_arguments`), with
    `#[serde(deny_unknown_fields)]`.
- **Texts.** Each tool's description is a markdown file,
  `rust/tn-mcp/tools/<tool>.md`, compiled in with `include_str!`. The server instructions are
  `rust/tn-mcp/instructions.md`. Plain files keep the texts reviewable against
  `docs/glossary.md` and easy to diff.
- **Seeding.** A one-shot script dumps the Python daemon's `tools/list` into these files and
  into a snapshot, `rust/tn-mcp/tests/tools_list.json`.
  - Until the switch, a test compares the Rust `tools/list` with the snapshot. Each difference
    is fixed or explained in the commit.
  - After the switch, the snapshot (`insta`) is the guard against accidental schema changes.
- **Python** keeps no tool schema at all.
- **Skills** (`skills/*/SKILL.md`, `plugins/debugging/skills`) are plugin content and do not
  move. Their install text changes (section 5.3).

### 4.4 The compute protocol schema: single source in Rust

- `tn-compute` defines the params and result struct of every method (section 2.7). A build
  step writes `rust/tn-compute/schema/compute.schema.json` (committed), and its sha256 is the
  handshake's `schema` (section 2.5).
- The Python package ships the same file. Its pydantic models are checked against it by a
  unit test, so the build fails when the two drift.
- Results stay loosely typed (`value` is free JSON) until the model port, because the payloads
  are large and evolve with the models. Params and the envelope are strict.

## 5. Missing Python, and what works without it

### 5.1 What a compute tool returns

The existing contract code is kept: `compute_unavailable` (ui-layer spec section 4.3), plus a
`reason`. The MCP result has `isError: true` and this text:

```json
{"error": "compute_unavailable",
 "reason": "not_installed",
 "feature": "analyze",
 "message": "analyze runs a statistical model, which needs the Telemetry Nerd compute package (Python). It is not installed on this machine.",
 "ask_user": "Ask the user whether to install it. It needs Python >= 3.12 and uv; then: uv tool install -c https://raw.githubusercontent.com/Fewbytes/telemetry-nerd/v0.3.0/constraints.txt 'telemetry-nerd-compute @ git+https://github.com/Fewbytes/telemetry-nerd@v0.3.0'. Do not install anything without the user's permission. Nothing needs restarting: the next call finds it.",
 "install_doc": "https://github.com/Fewbytes/telemetry-nerd/blob/v0.3.0/docs/install.md#compute",
 "without_compute": "query, show (plain marks), plot_data, plot_csv, query_distribution, fraction_over, the catalog, workspace and evidence tools all work now."}
```

| `reason` | When | The message adds |
|---|---|---|
| `not_installed` | probe finds no `telemetry-nerd-compute` | the text above |
| `version_mismatch` | the probe or `hello` is not this release | both versions; `uv tool install --reinstall …@vX.Y.Z` |
| `disabled` | `TN_COMPUTE=off` (agent-only mode, today's `compute_attached=False`) | "compute is turned off for this daemon" |
| `crashed`, `crash_loop` | the worker died | the last lines of `compute.log`; retry, or report the issue |
| `timeout` | the deadline passed | the deadline and how to narrow the time range |
| `no_python` (tier-2 only) | `run_code` with no compute install | as `not_installed`, plus the `analysis` extra for scipy and friends |

- **Panel payloads.** A compute feature that cannot run is drawn as today's `unavailable_layer`
  with this `reason`, and the UI shows the one-line install hint. The render core is always
  served.
- **The SessionStart hook.** `hook ensure` reports compute status once per session as context
  ("models need the compute package; it is not installed: ask the user before using analyze,
  …"). Not on every prompt.
- **Health.** `/api/health` gains
  `compute: {state, version, python, workers, reason}`.

### 5.2 Detecting compute

- **Where the daemon looks**, in order:
  1. `TN_COMPUTE` (a command line, split on whitespace; `off` disables);
  2. `telemetry-nerd-compute` on `PATH`;
  3. `~/.local/bin/telemetry-nerd-compute` (uv's tool bin dir, which is often missing from
     the `PATH` Claude Code starts with), or `$UV_TOOL_BIN_DIR`;
  4. with `TN_USE_SOURCE=1`, a source checkout: `uv run --directory <root> telemetry-nerd-compute`;
  5. in the container image, `/opt/venv/bin/telemetry-nerd-compute`, set as `TN_COMPUTE`.
- **The probe** (`--version --json`, ~50 ms) runs at startup in the background. A negative
  result is cached for 10 s only, so an install Claude just ran is found on the next call
  without a restart. The full `hello` handshake happens at the first spawn.
- **The tier-2 interpreter** is the compute package's own Python: `hello.tier2` says whether
  the exec loop (`telemetry_nerd.kernels.loop`, section 7, open question 5) is importable. One
  Python install serves models and tier-2. As built (P6, 69ix.26): `telemetry-nerd-compute
  kernel --parent-pid P --memory-mb 0` (the limits are applied by the daemon before exec) gets
  the socket as fd 3 and speaks the same JSON-RPC lines: it sends `hello` (`methods`
  `kernel.ingest`, `kernel.run`); `kernel.run {code, env, cwd}` answers `{status ok|error,
  result, error, traceback}` after `$/output {stream, text}` notifications for everything the
  cell printed; SIGINT to the kernel's process group interrupts a cell; `kernel.ingest
  {run_dir, node}` answers the run's outputs as a plan (`exchange/plan.py`: what
  `RunExchange.ingest_run` would store, tables as Arrow IPC files under `<run>/.ingest/`), which
  the daemon stores. The Python daemon drives the same kernel (`kernels/manager.py`); ipykernel
  and jupyter-client are gone from both.

### 5.3 `docs/install.md` changes

The page gets three sections, in this order:

1. **Telemetry Nerd (the binary).**
   - Plugin: downloaded automatically (section 8.4).
   - Manual: download `telemetry-nerd-<target>` from the release, check its sha256 against
     `telemetry-nerd.pins` or with `gh attestation verify`, put it on `PATH`, run
     `telemetry-nerd serve`.
   - The data-dir, env, sources and Elasticsearch text stays.
2. **Compute (optional: models and tier-2).**
   - Requires Python >= 3.12 and uv. The `uv tool install -c constraints.txt
     telemetry-nerd-compute` form, with the same version-pin advice as today.
   - The `analysis` extra (scipy and friends) moves here.
   - `telemetry-nerd compute status` checks the install.
   - A table of which tools need compute (section 5.4).
3. **Container.** Unchanged for users, with a new contents table.

Also:

- Remove "`uv tool install` the daemon", the node/npm build note (it moves to a dev section),
  and `TN_SHELL=rust`.
- Update the plugin section: the launcher resolves the binary, not a Python install.

### 5.4 Tools by what they need

| Needs | Tools |
|---|---|
| **No Python** | `query`, `query_distribution`, `fraction_over`, `split_outcome`, `show` (every plain mark, distribution panels, the indexed view, limits, ghost), `plot_data`, `plot_csv`, `table_import`, `reframe`, `suggest_y_view` (modes not backed by a profile), `annotate`, every `source_*`, `public_sources`, every `catalog_*`, `catalog_scan`, `entities`, `binding_suggest`, `binding_accept`, `show_binding` (role panels, except a Little's law role), `lesson_*`, `lessons_for`, `proposals_list`, `hypothesis_*`, `graph_*`, `finding_create`, `gap_create`, `reply`, `highlight`, `unhighlight`, every `workspace_*`, `panel_*`, `group_*`, `charts_clear`, `code_get`, and `run_sql` once it exists (`69ix.1`) |
| **Compute** | `analyze`, `spectrum`, `compare_seasonal`, `check_littles_law`, `fleet`, `filter`, `binding_verdict`, `operating_profile`, `show_marginal`, `set_overlays` (normal band), `show` with an analysis mark or `compute=["normal"]`, `suggest_y_view` against the profile |
| **Compute with tier-2** | `run_code`, `rerun_code` (plus the `analysis` extra for scipy, statsmodels, scikit-learn, ruptures, pywavelets) |

The agent-only product of the UI-layer spec works with the binary alone.

## 6. Tests

`pytest --collect-only` on `bb99954`: 3,927 tests, of which 3,673 run by default and 254 are
`-m calibration`. Classified by what each file imports and how it reaches the code:

| Class | Tests | What happens |
|---|---:|---|
| **Wire**: through MCP or HTTP (`live_daemon`, the ASGI client, `call_tool`) | 901 | Become **black-box tests against the binary**, still written in pytest. `live_daemon` gains `TN_TEST_DAEMON=<binary>`, as it has `TN_TEST_SHELL` today. Tests that inject a fake `Source` object in-process switch to HTTP fixtures: `promfixture` (PromQL), recorded `sources/replay.py` fixtures served by a small fixture server, and an ES fixture server. |
| **Internal**: call `TelemetryService`, `core/*`, `sources/*`, `catalog/*`, `charts/*`, `model/*` in-process | 2,044 | Split per file. Tests of a tool's behaviour (most of `core`, 412) are rewritten as black-box tests (above). Tests of a parser, validator or pure function (sources 173, charts 93, model 86, catalog 44, workspace 110, config 29, ...) are ported to `cargo test`, as table-driven cases with JSON fixtures shared with Python where they cover a Both module. |
| **Analysis-only**: call `analysis/` directly | 723 | **Stay Python**, against the compute package. About 170 of them cover Both modules (`exprkind` 75, `histogram` 28, `mergekind` 19, `resample` 13, `samples` 11, `distlod` 9, `fraction`, `quantiles`, `reference`, `outcome`). These also get Rust ports, and both run the same JSON cases. |
| **Mixed**: analysis plus core | 259 | `littles` (42), `verdicts` (43), `profiles`, `exchange`, `summary`, `show_binding`, `card`, ...: split along the seam of section 1.3. The compute half stays Python; the orchestration half becomes black-box. |
| **Calibration** (`-m calibration`, 14 files) | 254 | **Unchanged, Python-side**, against the compute package, until the model port. They call the analysis functions directly, so the daemon port cannot move a rate. The CI path filter changes to the compute package's paths. |

Plus:

- **The golden corpus (the parity gate for the switch).** Before any tool is ported (P2),
  record MCP and HTTP transcripts from the Python daemon over a fixed corpus: the
  `promfixture` scenarios, the replay fixtures, `tests/fixtures/*`, and the e2e specs' imports.
  This means every tool with representative arguments, and `/api/panels/{id}/data` for every
  panel kind with and without compute. The Rust daemon must reproduce them:
  - exact match for everything not numeric;
  - stated tolerances for floats from Both modules (summation order, `rust-port.md`
    section 7).

  Each difference is fixed or explained. None is accepted silently. This is how "never loosen
  a calibration bound" extends to the parts that are not calibrated.
- **Protocol tests.** The schema-drift test (section 4.4), plus the handshake, mismatch,
  crash, timeout and cancel paths, against a stub worker and the real one.
- **e2e** (Playwright on `promfixture`): runs against the binary.
  `playwright.rust-shell.config.ts` becomes the default config. One extra project runs the
  compute-free specs with `TN_COMPUTE=off`, plus one spec for the `compute_unavailable`
  rendering and install hint.
- **Integration** (`-m integration`, testcontainers): keeps the pytest harness. The tests spawn
  the binary pointed at the containers and drive it over MCP. Tests that called
  `sources/promql.py` directly (`test_promql_vm`, `test_sources_vm`, ...) become either
  black-box tests or Rust integration tests (`testcontainers-rs`) in `tn-sources`. The
  recommended split: black-box for user-visible behaviour, Rust for the adapter's wire details.
- **Network tests** (`-m network`): black-box tests against the binary.

## 7. Phases

Each phase ships alone: master stays releasable, and the Python daemon stays the default until
P7. Rust phases ship the binary as an opt-in daemon (`TN_DAEMON=rust`, an experimental flag in
`tn-launch`) that serves what it has ported and says plainly what it does not.

**The Rust daemon owns all stores from P3 on.** Python and Rust never open the same
`series.duckdb` (section 3.1). So the two daemons never run on one data dir. The opt-in binary
uses its own data dir until P7.

| Phase | What | Acceptance | Depends on |
|---|---|---|---|
| **P1: Compute process, in Python** | Carve the compute package out of today's code along section 1.3: `telemetry_nerd/compute/` (RPC server, the 14 handlers, a read-only dataset view over IPC inputs, `hello`). The Python daemon gets `RemotePanelCompute` and remote ops clients, the input-cache export, output ingest, the worker pool with limits, and the `compute_unavailable` reasons. Default: out of process. | All unit tests pass with compute out of process. Calibration passes. Zero callbacks in the mainline (section 2.6). The handoff benchmark is rerun. A killed worker during `analyze` gives `reason: crashed` and the next call works. `TN_COMPUTE=off` behaves as agent-only mode. | — (supersedes `t2e5.8`) |
| **P2: Black-box harness and golden corpus** | `TN_TEST_DAEMON`, HTTP fixture sources for in-process fakes, the corpus recorder and comparer, the tools/list snapshot dump. Convert the internal tests that test tool behaviour to black-box tests where cheap. | The corpus covers every MCP tool and every panel kind. The harness runs the suite against the Python daemon green. | — (parallel with P1) |
| **P3: Rust daemon skeleton and the UI layer** | The cargo workspace (section 4.1). Settings, data dir, lock, `daemon.json`. SQLite stores and DuckDB datasets. `/api/health`, static UI, `/ws`, `/ws/bridge`, presence, hooks. The MCP server with the tool registry from Rust structs and texts. Workspace, evidence and graph tools. `plot_data`, `plot_csv`, `table_import` and inline datasets, with their panels' render core. | The agent-only UI-layer contract works on the binary: corpus subset green, the e2e specs for inline data green. tools/list matches the snapshot for the ported tools. The thread/connection rule is enforced in code review and with a debug assertion. | P2 (supersedes `69ix.4`, with P4 and P6) |
| **P4: Sources, query and catalog** | `tn-sources` (all adapters, TLS, OAuth, SigV4), the series cache, `query`, `query_distribution`, `fraction_over`, `split_outcome`, `show` render core for every plain and distribution mark, the metric card, the catalog and learning (`catalog_scan`, `source_learn`, families, packs, bindings), the profile store (read side). | Every no-Python tool of section 5.4 is on the binary. Corpus green for them. e2e green except compute specs. Integration tests green through the binary. | P3 |
| **P5: Compute bridge in Rust** | `tn-compute`: probe, pool, spawn with limits, handshake, cancel, deadline, the IPC input cache with duckdb-rs, output ingest. Every compute call wired (section 2.7). Missing-Python UX (section 5). | The full corpus is green with the P1 compute package. The `compute_unavailable` reasons are tested end to end. Calibration green (unchanged). The handoff benchmark, rerun with duckdb-rs, is no worse than section 3.2. | P4, P1 |
| **P6: Tier-2 from Rust** | `tn-kernels`: the launcher (rlimit, cgroup, watchdog), run directories, exchange prepare and ingest, `run_code`, `rerun_code`, `code_get`. The kernel interpreter is the compute install's Python. | The tier-2 tests and the `code-view` e2e spec are green on the binary. A kernel OOM leaves the daemon up. | P4 |
| **P7: The switch release** | The binary becomes the daemon. `tn-launch` downloads it by default (section 8.4). The container image is rebuilt (section 8.3). `docs/install.md` is rewritten (section 5.3). The Python distribution becomes `telemetry-nerd-compute` (the daemon-side Python is deleted). The tests are migrated per section 6. Gemba-gated changes (section 8.1) land. | A fresh machine with no Python gets the plugin working, and compute tools return `compute_unavailable` / `not_installed` with the install text. After `uv tool install`, the same session's next `analyze` works. The container passes its smoke test. The release workflow attaches the binaries, `telemetry-nerd.pins`, and the compute wheel. | P5, P6, `69ix.18` |
| **Later: model port** (`69ix.5`) | Port the Python compute side to Rust, module by module behind the calibration suite. Then Python is needed only for tier-2. | `rust-port.md` section 7 | P7 |

### 7.1 Risks

- **Size.** About 45.6k lines to write in Rust, plus about 2k tests to move. P1 and P2 come
  first because they make every later step checkable.
- **DuckDB on musl.** `tn-shell` is static musl with no C dependencies. duckdb-rs `bundled`
  compiles DuckDB's C++, which needs a musl C++ toolchain (`zig cc` or a musl-cross g++), and
  build time grows by minutes. The alternative is a glibc build with an old baseline (open
  question 4). Resolved (69ix.43): `cargo zigbuild --target *-linux-musl` builds a static
  daemon (zig's libc++ and musl linked in) that opens and writes DuckDB files and runs in a
  libc-free container; `tn-shell` moved to its own crate with no C dependencies. A cold build
  takes about 20 min on 8 cores, so CI caches DuckDB's objects.
- **Binary size.** `tn-shell` is 11.8 MB (4.6 MB gzipped). DuckDB adds roughly 30 to 40 MB, and
  the embedded UI a few MB. Expect about 50 MB, about 18 MB gzipped. That is fine for a
  first-use download, but not inside the SessionStart hook's 30 s on a slow link (section 8.4).
- **Numeric drift in Both modules.** `resample`/LOD, `bucket_state`, `exprkind` and
  `born_counters` feed both the render core (Rust) and the models (Python). A panel and a model
  could read the same data differently. Covered by shared JSON cases and the golden corpus. The
  duplication ends with the model port.
- **rmcp coverage.** It must provide the streamable HTTP server, cancellation and progress
  forwarding (`69ix.13`). Verify each before P3. (The experimental `claude/channel` capability
  is no longer needed: channels are dropped, section 7.3.)
- **DuckDB file compatibility at the switch.** duckdb-rs must read the `series.duckdb` that
  Python's duckdb 2.x wrote. If its engine lags, existing caches and datasets do not open
  (open question 3).
- **First compute call latency.** 1 to 2 s of Python import on a cold worker. Mitigated by
  prewarm (section 2.2).
- **macOS.** No cgroups. RLIMIT_AS is unreliable there, so memory is bounded only by the
  watchdog. This is the same as for kernels today.

### 7.2 Decisions for the user

1. **Names.** Recommended: the binary is `telemetry-nerd`; the Python distribution is
   `telemetry-nerd-compute`, with console script `telemetry-nerd-compute`; the module stays
   `telemetry_nerd` at first, so imports and tests do not churn. Keeping the distribution name
   `telemetry-nerd` would put a Python `telemetry-nerd` script on `PATH` beside the binary.
2. **P1 in Python first, or skip it.** Recommended: do it. It costs about 1k lines of
   daemon-side Python that P7 deletes. In return it validates the protocol, the handoff and the
   seams against all 3,927 existing tests before any Rust depends on them, and it ships crash
   isolation for models on its own.
3. **Data dirs at the switch.** No backwards compatibility is promised. Choose one:
   - (a) keep `workspace.db` and `catalog.db` (SQLite: the same schemas, read directly) and
     drop `series.duckdb`. Panels then lose their data and show it as missing, and the cache
     refills.
   - (b) also carry `series.duckdb`, if the duckdb-rs engine version reads it (checked in P4).
   - (c) start fresh.

   Recommended: (b), falling back to (a).
4. **The Linux binary.**
   - musl static: no glibc floor, but it needs a musl C++ toolchain for DuckDB, and mimalloc.
   - glibc: dynamic libc, a 2.28+ baseline, an easier build.

   Recommended: try musl in P3 and fall back to glibc if DuckDB fights it.
5. **The tier-2 kernel protocol.**
   - Keep ipykernel and speak Jupyter/ZMQ from Rust.
   - Or replace it with a small exec loop in the compute package
     (`telemetry-nerd-compute kernel`), over the same socketpair JSON-RPC.

   Recommended: the exec loop. It removes ZMQ and jupyter_client from both sides, and
   `kernels/runtime.py` is most of it already (`rust-port.md` section 5 left this open). Note
   that `69ix.6`'s "fetch a python-build-standalone runtime on first use" conflicts with
   "never download Python". The plan here drops that part of `69ix.6`.
6. **Pool size and prewarm.** Recommended: default 2 workers, prewarm one after a session's
   first `query`. The alternatives are lazy only, or spawning at daemon start when compute is
   installed.
7. **Exact version match** between the binary and compute for releases (section 2.5).
   Recommended: yes. The alternative is matching only the protocol and schema hash.
8. **Dev tooling stays Python** (`promfixture`, `queue_sim`, `workshop_*`, `evals`, `replay`).
   Recommended: yes. They talk to the daemon over HTTP or MCP, and CI already has Python for
   the compute tests.
9. **The compute scratch location**: the data dir (recommended; one volume) or a tmpfs
   runtime dir.

### 7.3 Decided (user, 2026-12-24)

- 1, 2, 3: as recommended (names; P1 in Python first; data dirs (b) falling back to (a)).
- 4: release binaries for linux x86_64 and arm64, and macOS Intel (x86_64) and Apple silicon
  (arm64). musl vs glibc for Linux stays a build choice (try musl).
- **Python JSON**: the compute side and its protocol code use `orjson` or `msgspec`, never the
  standard `json` module (speed, and msgspec's typed structs for the protocol messages).
- **No Python download**, anywhere: the user installs Python and `uv tool install`s the compute
  package; `69ix.6` is rescoped accordingly.
- 5-9: as recommended (exec-loop kernel in the compute package; pool of 2, one prewarmed after a
  session's first `query`; exact version match for releases; dev tooling stays Python; compute
  scratch in the data dir).
- **Binary delivery**: npm per-platform optional packages (esbuild-style `os`/`cpu`, no install
  scripts) installed by Claude Code's plugin dependency install, with the SessionStart download
  into `${CLAUDE_PLUGIN_DATA}` (sha256 pins) as the fallback.
- **Claude Code channels dropped**: no `claude/channel` capability, no
  `notifications/claude/channel`, no `--dangerously-load-development-channels` start flag. UI
  messages reach Claude Code only through the pending queue and the UserPromptSubmit hook; the
  stdio bridge reports presence on `/ws/bridge` and nothing else. The daemon keeps push delivery
  on `/ws/bridge` for the pi extension. `69ix.28` (channel capability in the Rust port) is moot.
  The future wake-up path is MCP events (`srbw`).

## 8. Line, CI and packaging

### 8.1 Gemba-gated files (listed here, not changed by this document)

**`justfile`**

- `rust-check` becomes workspace-wide:
  `cargo fmt --all --check && cargo clippy --workspace --all-targets --all-features --locked -- -D warnings && cargo test --workspace --locked`.
  The per-crate loop goes away when the crates join the workspace.
- `ci` builds the binary before pytest (`cargo build --release --locked -p tn-daemon`) and
  exports `TN_TEST_DAEMON`.
- `e2e` uses the binary.
- `test-calibration` is unchanged except for paths.
- `verify-install` checks the binary (embedded UI, `--version`, `serve` smoke) and the compute
  wheel (no daemon modules, `--version --json`).
- New recipes: `compute-wheel`, `golden-record`, `golden-check`.
- `docker-build` and `docker-build-full` build the new Dockerfile stages.

**`Dockerfile.line`**

- A C++ toolchain for duckdb-rs `bundled`. For musl, also `zig` or a musl-cross g++, plus the
  musl target in the pinned toolchain.
- A warmed cargo cache: `cargo fetch` and a release build of the workspace's dependencies at
  image build, so DuckDB's C++ is not compiled on every `just ci`. Optionally `sccache`.
- Python stays (compute tests, calibration, `promfixture`).
- The image needs a `just line-image` rebuild after each Cargo dependency bump, as it does today
  for Python and Playwright bumps.

**`.github/workflows/ci.yml`**

- A Rust job with `Swatinem/rust-cache` that builds the binary as an artifact. The Python
  (compute), e2e and integration jobs download it.
- The calibration path filter moves to the compute package's paths and `rust/tn-nullsim`.

**`.github/workflows/release.yml`**

- The `shell` job becomes `daemon`: it builds `telemetry-nerd-<target>` for
  `x86_64`/`aarch64` Linux (musl or glibc, decision 4) and `aarch64`/`x86_64` Darwin, attests
  them, and writes `telemetry-nerd.pins`.
- The `wheel` job builds `telemetry-nerd-compute`.
- `github-release` attaches the binaries, the pins and the wheel.

**`.github/workflows/image.yml`**: the new Dockerfile stages (section 8.3).
**`.github/workflows/stress.yml`**: calibration paths.

**`scripts/check_version.py`**: one version in `rust/Cargo.toml`
(`[workspace.package] version`), `pyproject.toml` and `.claude-plugin/plugin.json`.

### 8.2 Other files (not gemba-gated)

- `pyproject.toml`: renamed to `telemetry-nerd-compute`. Dependencies drop `mcp`, `starlette`,
  `uvicorn`, `httpx`, `botocore`, `pyyaml`, `duckdb` (unless tier-2 keeps it for user code; it
  does today, so it moves to the tier-2 dependencies), and `jupyter-client` (with the exec loop).
  The script becomes `telemetry-nerd-compute`. `constraints.txt` is regenerated.
- `hatch_build.py`: no UI bundling. The UI goes into the binary.
- `docs/release.md` step 6: copy `telemetry-nerd.pins`.

### 8.3 The container image

Stages:

1. `ui` (node): `npm ci && npm run build`.
2. `rust` (rust image, pinned toolchain): `cargo build --release --locked -p tn-daemon`, with
   `ui/dist` embedded.
3. `compute` (uv): `uv build --wheel`, then install the compute wheel with `-c constraints.txt`
   into `/opt/venv`, plus `[analysis]` for `-full`. Same stripping as today.
4. Final: `python:3.14-slim-trixie`, with the binary at `/usr/local/bin/telemetry-nerd` and
   `/opt/venv`.
   - `ENV TN_COMPUTE=/opt/venv/bin/telemetry-nerd-compute`
   - `ENTRYPOINT ["telemetry-nerd"]`, `CMD ["serve"]`
   - `HEALTHCHECK CMD ["telemetry-nerd", "health"]` (no Python in the health path)

Slim and `-full` stay. Python is no longer in the daemon's path: a broken venv costs only
compute, and `/api/health` reports that. `TN_CONTAINER` in `tn-launch` execs
`telemetry-nerd bridge` inside the container, as today.

### 8.4 The plugin

- **`scripts/tn-launch` resolves one binary**, in order:
  1. `TN_BIN`;
  2. a source checkout's `rust/target/release/telemetry-nerd` (with `TN_USE_SOURCE=1`, or
     when no download is pinned);
  3. the pinned release download, cached at
     `${CLAUDE_PLUGIN_DATA}/bin/<sha256>/telemetry-nerd`;
  4. `TN_CONTAINER`.
- **Why `CLAUDE_PLUGIN_DATA`.** It is the plugin's persistent directory:
  `~/.claude/plugins/data/<id>/`, exported to hook and stdio MCP processes, kept across plugin
  updates, and removed on uninstall. `${CLAUDE_PLUGIN_ROOT}` changes with every update. When
  `CLAUDE_PLUGIN_DATA` is unset (a source checkout used directly), the launcher falls back to
  `${XDG_CACHE_HOME:-~/.cache}/telemetry-nerd/bin`.
- **The Python fallback is removed.** A missing or failing binary is an error with the manual
  download instructions.
- **Download and pins.** The pins move from `scripts/tn-shell.pins` to
  `scripts/telemetry-nerd.pins`, with the same format and trust argument: the pin lives in the
  plugin tree, and the release page is not trusted. Download, sha256 check, `.part.<pid>` then
  `mv`: all as today.
- **Who downloads.**
  - The SessionStart hook (`tn-launch ensure`) starts the download in the background and
    returns at once. It must not use the hook's 30 s budget on a slow link.
  - The MCP `bridge` start waits for it, up to `TN_DOWNLOAD_TIMEOUT` (default 120 s), or
    downloads itself if no download is running. A lock file in the cache dir keeps it to one
    download.
  - `pending` never downloads. It stays silent if the binary is not there yet.
- **`plugin.json`.** Add
  `"network": {"hosts": ["github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"]}`
  for transparency; it changes no permission. **Do not add a top-level `bin/` directory**:
  claude.ai and Cowork refuse to install a plugin that has one.
- **No Python anywhere in the plugin path.** `hook ensure` reports compute status once
  (section 5.1). Python appears only when the user installs compute.

## 9. Tracking

Cards under `telemetry-nerd-69ix`, label `rust-port`, one per phase P1 to P7, with dependencies
as in section 7. Relations:

- P1 supersedes `t2e5.8` (its allocation of the dataset store, kernel and retro to compute is
  replaced).
- P3 supersedes `69ix.4` (P4 and P6 finish its scope).
- `69ix.5` (model port) depends on P7.
- `69ix.6` is commented: its runtime download conflicts with "never download Python", and its
  launcher work is P6.
