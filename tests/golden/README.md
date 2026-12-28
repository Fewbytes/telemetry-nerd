# Golden corpus and black-box harness (69ix.22)

The parity gate for the Rust daemon (spec
`docs/superpowers/specs/2026-12-24-rust-daemon-python-compute-design.md`, sections 6 and 7 P2).
What the Python daemon answered to a fixed, scripted session was recorded here; the daemon binary
replaced it (69ix.27.4) by replaying the same session with the same answers: exact for everything
that is not a number, within a stated tolerance for floats. The corpus now guards the binary.

## Commands

```bash
just golden-check                            # build the binary, replay, diff (scripts/golden.py check)
just golden-record                           # re-record tests/golden/corpus from the binary
uv run python scripts/golden.py check        # replay against $TN_TEST_DAEMON (default: the
                                             # release binary, rust/target/release/telemetry-nerd)
uv run python scripts/golden.py record --out /tmp/corpus   # record elsewhere, to compare
uv run python scripts/golden.py stability    # record twice in memory and diff the two (must be 0)
uv run pytest tests/golden -m golden         # the same check, one pytest case per step

uv run pytest tests/unit -m blackbox -n auto # the wire tests, against the binary
```

`record`, `check` and `stability` take any `TN_TEST_DAEMON` form except a URL: the corpus has to
start the daemon itself, on its own fixture source, with a frozen clock. The route list
(`coverage.routes`) is tn-api's `ROUTES` table.

A change to the daemon that changes a recorded answer makes `check` fail. That is the
point. Re-record (`record`), and review the corpus diff in the same commit as the change. A diff
nobody can explain is a bug.

## How a run is made deterministic

- **Frozen clock.** The fixture source and the daemon both run with
  `TN_TEST_NOW_MS=1767571200000` (2026-01-05T00:00Z). `telemetry_nerd.model.time.now_ms` returns
  it, so `now-2h` is a fixed instant, `created_at_ms` stamps are constant, and the fixture's demo
  series are anchored at that instant. The Rust daemon must honour the same variable. It is a
  test hook only, and durations use monotonic clocks.
- **Fresh state.** Each session gets a new data dir, a new promfixture source
  (`python -m telemetry_nerd.devtools.promfixture`, seeded with `devtools.synthetic.demo_text`),
  and its own imported scenarios (`tests/golden/scenarios.py`: Little's law triple, RED/USE
  services, an 8-day seasonal metric, a 40-pod fleet, a periodic signal, the SPC demo). All are
  seeded and computed from the frozen "now", never from the wall clock. The fixture also serves
  front doors under path prefixes (its root stays a bare PromQL API, so discovery against the
  root is refused): `/es` a fixture Elasticsearch over seeded request-log documents
  (`promfixture/esfixture.py`), `/grafana` and `/kibana` a Grafana and a Kibana that list this
  server and that Elasticsearch (`promfixture/frontdoors.py`). The `gaps` session
  (`gaps_session.py`) drives them: discovery, `grafana=`+`uid=` connects, an ES-flavour source,
  and the success paths of split_outcome and name-template families.
- **Seeded ids, not literals.** Daemon ids (`d_…`, `p_…`, `w_…`: the frozen clock's milliseconds
  and random bits) are deterministic: the daemon runs with `TN_ID_SEED` (`golden.py: ID_SEED`),
  and ids minted in the same millisecond count up from the first. The script reads them from
  earlier answers, so inserting a step shifts later ids in the corpus but never breaks the
  script. An id the script needs to name nothing is well-formed (`p_zzzzzzzzzzzzzzzz`).
- **Normalisation** (`tests/blackbox/golden.py: normalize`): the daemon URL becomes `<daemon>`,
  the source URL `<source>`, the data dir `<data_dir>`, other `/tmp` paths `<tmp>`, UUIDs
  `<uuid>`. Keys in `VOLATILE_KEYS` (durations, pids, session ids) become `<volatile>`. JSON
  embedded in strings is parsed and normalised as structure (`{"$json": ...}`). Floats are
  rounded to 12 significant digits. NaN and ±Inf become strings.

## Layout

| Path | What |
|---|---|
| `script.py` | The session scripts. `SESSIONS` names each one and the daemon environment it runs under: `main` (compute attached) and `compute_off` (`TN_COMPUTE=off`, agent-only mode) |
| `scenarios.py` | The series the script imports into the fixture source |
| `corpus/index.json` | The frozen "now", every session's ordered step ids, and coverage (tools and routes covered, out of the total, and which are missing) |
| `corpus/<session>/<step>.json` | One step: `kind` (`mcp`, `http`, `ws`), the normalised request, the normalised response (MCP: `is_error` and parsed `content`; HTTP: status, content type, body; websocket: the frames read) |
| `corpus/tools_list.json` | `tools/list` as the Python daemon serves it: name, description, input schema and annotations, in registration order. The Rust registry (P3, spec 4.3) must reproduce it exactly |
| `tolerances.json` | Field-level comparison rules (below) |
| `test_corpus.py` | The check as pytest cases (`-m golden`, opt-in) |

## Tolerances

`diff` compares non-numbers exactly (type included: `1` is not `true`), and lists and dict keys
exactly. A float pair passes when `math.isclose(want, got, rel_tol=1e-9, abs_tol=1e-12)`. A rule
in `tolerances.json` widens that for named fields:

```json
{"step": "main/analyze-*", "path": "$.content[0].series[*].spc.*", "rel": 1e-6,
 "why": "Rust sums in another order (rust-port.md section 7)"}
```

`step` is an fnmatch glob over `<session>/<step id>` (or `tools_list`). `path` is a glob
over the JSON path the diff prints in which only `*` is special (any run of characters):
brackets are literal, so `$.content[0]` names item 0 and `[*]` any index. `ignore: true` skips a field. `canonical_ids: true` (path `$`)
compares daemon ids (`d12`, `p3`, `pg1`) up to a consistent renaming within the step. It is used
for the binding steps, whose roles are fetched concurrently: which role's dataset gets the lower
counter follows which response lands first. Those steps run last in `main`, so no later step
reads their ids. Every rule needs a `why`, and
the loader rejects a rule without one. This is how "never loosen a calibration bound" extends to
the parts that are not calibrated: a difference is fixed or explained, never accepted silently.

## The black-box harness

`tests/blackbox/harness.py` starts daemons and fixture sources as processes. `TN_TEST_DAEMON`
selects the daemon:

| Value | Daemon |
|---|---|
| unset | the release binary, `rust/target/release/telemetry-nerd` (a test fails, naming the `cargo build`, when it is not built) |
| a binary or command | run as a subprocess. `{port}`, `{data_dir}`, `{source_url}` and `{source_flavor}` are substituted. Without them, `serve --port P --data-dir D --source-url U --source-flavor F` is appended |
| `http(s)://...` | an already-running daemon. Black-box unit tests skip, and the corpus refuses it |

A process daemon gets a fresh data dir, the caller's environment minus `TN_*` variables,
`XDG_DATA_HOME` and `XDG_CONFIG_HOME` inside the data dir, and `BROWSER=true`, so it never opens
a browser. It finds its compute worker, `telemetry-nerd-compute`, on `PATH` (`uv run` puts the
venv's there).

In `tests/unit`, the `live_daemon` and `wire` fixtures start such a daemon, backed by a
promfixture source shared per worker. Every test that uses one is marked `blackbox`
automatically:

- `live_daemon`: a real daemon on a port (`.url`, `.mcp_url`).
- `wire`: `wire.target` is the daemon's MCP URL (what `mcp.Client` takes), `wire.url` its base
  URL, `wire.http()` an httpx client on it.

Tests without them run in-process against the compute package (analysis, calibration, the
compute handlers through `tests/unit/compute_inputs.py`, tier-2 run dirs through
`tests/unit/run_dirs.py`).
