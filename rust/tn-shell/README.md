# tn-shell (beads 69ix.9, 69ix.10, 69ix.12, 69ix.43)

Crate `rust/tn-shell`: the bridge, hooks and daemon autostart, and the `tn-shell` binary. It
must not depend on DuckDB, SQLite or the daemon's store crates: the plugin runs this binary on
every session start and every prompt, so it stays small and pure Rust (static musl with plain
`cargo build`). The `telemetry-nerd` daemon binary (crate `rust/tn-daemon`) links this crate
for `bridge` and `hook` and adds `serve`, the daemon itself.

It began as the first slice of the Rust port (`design-docs/rust-port.md`, epic 69ix): a front
over the Python daemon. The Python daemon is gone (69ix.27.4); `tn-shell serve`, that front,
remains for its e2e job (`ui/playwright.rust-shell.config.ts`) and runs the binary's `serve` as
its child.

## Commands

```bash
cargo build --release --manifest-path rust/Cargo.toml -p tn-shell -p tn-daemon
B=rust/target/release/tn-shell

# stdio MCP bridge for one Claude Code session: --daemon-url / TN_DAEMON_URL must be healthy and
# are never spawned; otherwise the daemon is autostarted (below); --no-autostart.
$B bridge

# plugin hooks (SessionStart, UserPromptSubmit): stdout is session context
$B hook ensure
$B hook pending [--consumer C]

# the 69ix.9 front: binds 7070 and runs `telemetry-nerd serve` on a free loopback port.
# Arguments after -- go to `telemetry-nerd serve`.
$B serve --port 7070 --ui-dir ui/dist -- --source-url http://127.0.0.1:8428
#   --daemon "telemetry-nerd"     command that runs the daemon binary (env TN_DAEMON_CMD)
#   --upstream http://127.0.0.1:N front an already running daemon instead of a child
```

## In the plugin

`scripts/tn-launch` runs `tn-shell bridge` and `tn-shell hook ensure|pending` when `tn-shell`
sits beside the `telemetry-nerd` binary it resolved (`TN_BIN`, a source build, the npm platform
package or the pinned download in `${CLAUDE_PLUGIN_DATA}/bin/<sha256>/`; docs/install.md); the
shell autostarts the `telemetry-nerd` next to its own executable. Without a `tn-shell` there,
`telemetry-nerd` runs the bridge and hooks itself (it links this crate).

### The bridge's forwarding (69ix.13)

- Cancellation: Claude Code's `notifications/cancelled` drops the forwarded call, and rmcp tells
  the daemon (`notifications/cancelled` for the abandoned request); the daemon stops the compute
  call (spec 2.4). The client gets `<tool> was cancelled`.
- `notifications/tools/list_changed`: the bridge re-fetches the daemon's tool list when its MCP
  session reconnects and when the presence socket (`/ws/bridge`) reconnects, and announces a
  change. A bridge that started with the daemon down (`--no-autostart`) gets the tools once the
  daemon is up; a daemon restarted as another version brings its own tools.
- A dead daemon: a bridge that autostarted the daemon (no `--daemon-url`, no `TN_DAEMON_URL`, no
  `--no-autostart`) runs `ensure_daemon` again when a tool call cannot connect, then makes the
  call. An explicit URL is never spawned, so there a call fails with `daemon unreachable` until
  the daemon is back.
- Progress is not forwarded: the daemon sends none.
- Runtime: the bridge runs on a current-thread tokio runtime (3 threads, 12.7 MB RSS, was 11
  threads and 13.8 MB with a worker per core); `serve` on two workers.

### Daemon autostart (`src/daemon.rs`, a port of the Python daemon's `daemon.py`)

Same `daemon.lock` (`flock(2)` LOCK_EX|LOCK_NB polled every 50 ms for at most 15 s; on timeout
one last health check of the state URL then the default URL), same `daemon.json` (read only; the
daemon writes it), same health probe (`GET /api/health`, 200 and truthy `ok`, 1 s), same spawn
(`serve --data-dir --source-url --source-flavor --host --port [--allowed-host=...]`, stdin
`/dev/null`, stdout and stderr appended to `daemon.log`, `setsid`, inherited environment), same
15 s wait polling health every 200 ms, same error messages. Settings come from the same env as
`Settings.from_env()` (`settings.rs`), with the same `ValueError`s for bad values: port
`TN_PORT` (default 7070), data dir `TN_DATA_DIR` (default `$XDG_DATA_HOME/telemetry-nerd`, else
`~/.local/share/telemetry-nerd`). The shell's and the binary's hooks interoperate on one data dir
(tested: four shell and two binary `ensure`s at once spawn one daemon).

Differences, on purpose:
- the command: Python spawned `sys.executable -m telemetry_nerd.cli`; the shell runs
  `TN_DAEMON_CMD` (split on whitespace; tests use it to watch the spawns), else the
  `telemetry-nerd` beside its own executable, else itself when it is `telemetry-nerd`, else
  `telemetry-nerd` on PATH.
- no `--ui-dir`: the daemon serves the UI embedded at build time.
- a spawned process that exits non-zero before it is healthy (no binary, bad flag) is
  reported at once instead of after the full 15 s.
- no TLS in the HTTP client (reqwest without a TLS backend): an `https://` `TN_DAEMON_URL` is
  "not healthy". The daemon is loopback HTTP everywhere today.

### Session identity (design-docs/workspace-scoping.md section 9)

The bridge's agent id (`X-TN-Agent` on its MCP calls) and its `/ws/bridge` consumer are one id:
`TN_CONSUMER`, else `claude-<id>`, where the id comes from `CLAUDE_CODE_SESSION_ID` (Claude
Code exports it; its value is the hook's stdin `session_id`), else `CLAUDE_SESSION_ID`, else
the bare `claude` (no session id: the daemon logs a warning, and per-session delivery is off).
The prompt hook claims as `claude-<stdin session_id>`. So a session's calls, its presence and
its claims meet in one agent, and its messages are routed to it while its bridge is connected.
`tn-shell serve` (the test front) passes each client's `X-TN-Agent` on, an upstream per agent.

### Hooks (`src/hooks.rs`, a port of `_cmd_ensure` / `_cmd_pending`)

Byte-identical stdout and the same exit status as the Python, checked black-box against a stub
daemon (`tests/unit/test_rust_shell.py`: delivery, refused claim, empty, HTTP errors, bad JSON,
unhealthy; consumer from `--consumer`, `TN_CONSUMER`, stdin `session_id`; lesson and proposal
lines; invalid env). Python renders JSON values with `str()`; `hooks::py_str` does the same
(`3.0`, `True`, `None`). Where Python would crash on a malformed daemon answer (a JSON list
instead of an object) the binary stays silent.

Measured on an 8-core Linux box (loaded: loadavg ~24 from concurrent test runs, which inflates
the Python numbers; on a quiet box Python's import alone is ~1-2 s), median of 7:

| | Python | Rust |
| --- | --- | --- |
| `pending` via tn-launch (PATH probe + run) | 7.0 s | 25 ms |
| `ensure` via tn-launch, daemon up | 8.1 s | 23 ms |
| `pending` direct (`python -m telemetry_nerd.cli` / `tn-shell hook`) | 3.9 s | 16 ms |
| max RSS, `pending` | 161 MB | 11 MB |

`test_hook_latency_python_vs_rust` prints the direct `pending` numbers on each run.

## Binary distribution

A release asset per platform (`tn-shell-<target>`, a bare static executable), pinned by sha256
in `scripts/tn-shell.pins` beside the daemon's `scripts/telemetry-nerd.pins`, shipped in the npm
platform packages and downloaded by `scripts/tn-launch` into the same directory as
`telemetry-nerd` (docs/install.md; the launcher's header has the details).

| uname | target |
| --- | --- |
| Linux x86_64 | `x86_64-unknown-linux-musl` |
| Linux aarch64/arm64 | `aarch64-unknown-linux-musl` |
| Darwin arm64 | `aarch64-apple-darwin` |
| Darwin x86_64 | `x86_64-apple-darwin` |

musl (static, no glibc floor) works out of the box: no C dependencies, no TLS, so no
`musl-tools` either. musl's malloc costs the shell nothing measurable (69ix.20, `bench.py`, loaded
8-core box): stdio bridge `workspace_list` 3.2-3.5 ms musl vs 3.5-3.7 ms glibc, bridge RSS 10.3
vs 12.6 MB, front RSS after the bench 12.9 vs 14.1 MB. mimalloc would need `cc`, which this crate
must not have.

### Release workflow

`.github/workflows/release.yml`, job `binaries` (69ix.43): per target, `tn-shell-<target>` and
the daemon `telemetry-nerd-<target>`, smoke-tested (`scripts/smoke-binaries.sh`), attested and
attached with `tn-shell.pins` and `telemetry-nerd.pins`. Linux builds the daemon with `scripts/build-musl`
(rust:<version>-alpine, linking DuckDB's official musl static library; `tn-shell` builds with
plain cargo); macOS builds natively. DuckDB is never compiled (`scripts/duckdb-lib`). ci.yml's `rust-static` job builds the x86_64 musl pair on every change under `rust/`.

`docs/release.md`, step 6 (the post-release `-dev` bump): copy the release's `tn-shell.pins`
and `telemetry-nerd.pins` into `scripts/`. Users can check provenance with
`gh attestation verify <binary> --repo Fewbytes/telemetry-nerd`.

## Black-box checks

```bash
cargo test && cargo clippy -- -D warnings
# unit tests that use `live_daemon` then run through the shell, plus the stdio bridge tests
# test_rust_shell.py also covers autostart (real daemons), concurrent starts, hook parity and the
# restart of a daemon that died; rust/tn-shell/tests/forwarding.rs (cargo test) covers
# cancellation, tools/list_changed and revival against a stub daemon
TN_TEST_SHELL=$PWD/$B uv run pytest tests/unit/test_rust_shell.py tests/unit/test_bridge.py
# Playwright e2e with the shell on the daemon port
cd ui && npx playwright test -c playwright.rust-shell.config.ts
# startup, per-request overhead, RSS
uv run python rust/tn-shell/bench/bench.py --shell $B
```
