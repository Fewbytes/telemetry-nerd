# tn-shell (prototype, bead 69ix.9)

A Rust front for Telemetry Nerd: MCP, HTTP and the websocket channels, over the Python daemon
as compute server. First slice of the Rust port (`design-docs/rust-port.md`, epic 69ix).
**Opt-in only**: the Python entry points (`telemetry-nerd serve`, `telemetry-nerd bridge`) stay
the default, and nothing in install or CI builds or needs this crate.

## The seam

The Python daemon already has the shape a front needs; the shell uses it unchanged:

- `/mcp`: the daemon's MCP server (streamable HTTP). The shell is an MCP **client** of it: it
  fetches `tools/list` at startup (tool schemas stay single-source, in Python) and forwards
  `tools/call` over one persistent session.
- `/api/*`: the HTTP API, proxied verbatim (method, path, query, headers, streamed bodies).
- `/ws` (UI events) and `/ws/bridge` (channel delivery): relayed frame by frame. The browser's
  `Origin` and `Host` go upstream, so Python's own Origin check decides.

The only Python change: `TN_PUBLIC_URL` (config.py) makes the daemon advertise the shell's URL
in links and in `daemon.json` while it listens on a private port.

## Commands

```bash
cargo build --release --manifest-path rust/tn-shell/Cargo.toml
B=rust/tn-shell/target/release/tn-shell

# Front a child daemon: the shell binds 7070; Python runs on a free loopback port.
# Arguments after -- go to `telemetry-nerd serve`.
$B serve --port 7070 --ui-dir ui/dist -- --source-url http://127.0.0.1:8428
#   --python "telemetry-nerd"     command that runs the Python CLI (default: uv run telemetry-nerd;
#                                 env TN_SHELL_PYTHON)
#   --upstream http://127.0.0.1:N front an already running daemon instead of a child

# stdio MCP bridge for one Claude Code session (in place of `telemetry-nerd bridge`).
# Does not autostart a daemon: point it at a running one (TN_DAEMON_URL works too).
$B bridge --daemon-url http://127.0.0.1:7070
```

Claude Code with the Rust bridge: in `.mcp.json` (local only), replace the `tn-launch bridge`
command with the binary and `["bridge"]`.

## Black-box checks

```bash
cargo test && cargo clippy -- -D warnings
# unit tests that use `live_daemon` then run through the shell, plus the stdio bridge tests
TN_TEST_SHELL=$PWD/$B uv run pytest tests/unit/test_rust_shell.py tests/unit/test_bridge_channel.py \
  tests/unit/test_api.py tests/unit/test_hook_commands.py
# Playwright e2e with the shell on the daemon port
cd ui && npx playwright test -c playwright.rust-shell.config.ts
# startup, per-request overhead, RSS
uv run python rust/tn-shell/bench/bench.py --shell $B
```
