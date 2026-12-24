# Golden corpus and black-box harness (69ix.22)

The parity gate for the Rust daemon (spec
`docs/superpowers/specs/2026-12-24-rust-daemon-python-compute-design.md`, sections 6 and 7 P2).
What the Python daemon answers to a fixed, scripted session is recorded here. Any daemon that
claims to replace it replays the same session and must give the same answers: exact for
everything that is not a number, within a stated tolerance for floats.

## Commands

```bash
uv run python scripts/golden.py record       # re-record the corpus from the Python daemon
uv run python scripts/golden.py check        # replay against $TN_TEST_DAEMON (default: python)
uv run python scripts/golden.py check --daemon /path/to/tn   # against a binary
uv run python scripts/golden.py stability    # record twice in memory and diff the two (must be 0)
uv run pytest tests/golden -m golden         # the same check, one pytest case per step

TN_TEST_DAEMON=python uv run pytest tests/unit -m blackbox -n auto   # wire tests, daemon process
```

`record` accepts only the Python daemon. `check` and `stability` take any `TN_TEST_DAEMON` form
except a URL: the corpus has to start the daemon itself, on its own fixture source, with a frozen
clock.

A change to the Python daemon that changes a recorded answer makes `check` fail. That is the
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
  seeded and computed from the frozen "now", never from the wall clock.
- **Counters, not literals.** Daemon ids (`d3`, `p12`, `h1`, `w4`) are deterministic counters.
  The script reads them from earlier answers, so inserting a step shifts later ids in the corpus
  but never breaks the script.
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

`step` is an fnmatch glob over `<session>/<step id>` (or `tools_list`). `path` is an fnmatch glob
over the JSON path the diff prints. `ignore: true` skips a field. `canonical_ids: true` (path `$`)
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
| unset | in-process: uvicorn in a thread over the real app (tests may reach `service`) |
| `python` | `python -m telemetry_nerd.cli serve ...`, as a subprocess |
| a binary or command | run as a subprocess. `{port}`, `{data_dir}`, `{source_url}` and `{source_flavor}` are substituted. Without them, `serve --port P --data-dir D --source-url U --source-flavor F` is appended |
| `http(s)://...` | an already-running daemon. Black-box unit tests skip, and the corpus refuses it |

A process daemon gets a fresh data dir, the caller's environment minus `TN_*` variables,
`XDG_DATA_HOME` inside the data dir, and `BROWSER=true`, so it never opens a browser.

In `tests/unit`, the `live_daemon` and `wire` fixtures follow the mode. Every test that uses
one is marked `blackbox` automatically:

- `live_daemon`: as before, a real daemon on a port. In black-box mode it is the process,
  backed by a promfixture source shared per worker.
- `wire`: for tests that used `build_mcp(make_service(tmp_path), url)`. `wire.target` is the
  FastMCP server object in-process, or the daemon's MCP URL in black-box mode. `mcp.Client`
  accepts either. `wire.url` is the public URL (`http://x` in-process). `wire.http()` returns a
  TestClient, or an httpx client with the same API.
- `.service` on either fixture skips the test in black-box mode: such a test checks internals.
- `@pytest.mark.inprocess` keeps a test in-process in black-box mode (for example, one that
  depends on the fake source factory).
