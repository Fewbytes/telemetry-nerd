# tn-shell (prototype, beads 69ix.9, 69ix.10, 69ix.12)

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
- `/ws` (UI events) and `/ws/bridge` (bridge presence, pi push delivery): relayed frame by frame. The browser's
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

# stdio MCP bridge for one Claude Code session (in place of `telemetry-nerd bridge`): same
# flags and URL resolution (--daemon-url / TN_DAEMON_URL must be healthy and are never spawned;
# otherwise the daemon is autostarted as ensure_daemon does; --no-autostart).
$B bridge

# plugin hooks, in place of `telemetry-nerd ensure` / `telemetry-nerd pending`: same stdout
$B hook ensure
$B hook pending [--consumer C]
```

## In the plugin (opt-in)

`scripts/tn-launch` routes `bridge`, `ensure` and `pending` to the binary when asked:

```bash
export TN_SHELL=rust           # TN_SHELL=python (or unset) keeps Python
export TN_SHELL_BIN=/path/to/tn-shell   # optional: which binary (alone, it does not opt in)
```

The binary is, in order: `TN_SHELL_BIN`; `rust/tn-shell/target/release/tn-shell` in a source
checkout (`cargo build --release ...`); the release download pinned in `scripts/tn-shell.pins`,
cached under `${TN_SHELL_CACHE:-${XDG_CACHE_HOME:-~/.cache}/telemetry-nerd/tn-shell}/<sha256>/`.
The launcher probes it with `--version`; a missing, failing or mismatched binary falls back to
the Python CLI with a stderr note, so opting in never breaks a session. Not with `TN_CONTAINER`
(unless `TN_DAEMON_URL` is set): that route stays Python. The default stays Python until a
release ships the binary and pins it; then the default can become `rust`.

### Daemon autostart (`src/daemon.rs`, a port of `daemon.py`)

Same `daemon.lock` (`flock(2)` LOCK_EX|LOCK_NB polled every 50 ms for at most 15 s; on timeout
one last health check of the state URL then the default URL), same `daemon.json` (read only; the
daemon writes it), same health probe (`GET /api/health`, 200 and truthy `ok`, 1 s), same spawn
(`serve --data-dir --source-url --source-flavor --host --port [--allowed-host=...]`, stdin
`/dev/null`, stdout and stderr appended to `daemon.log`, `setsid`, inherited environment), same
15 s wait polling health every 200 ms, same error messages. Settings come from the same env as
`Settings.from_env()` (`settings.rs`), with the same `ValueError`s for bad values. Rust and Python
callers interoperate on one data dir (tested: four Rust and two Python `ensure`s at once spawn
one daemon).

Differences, on purpose:
- the CLI prefix: Python spawns `sys.executable -m telemetry_nerd.cli`; the binary has no
  interpreter of its own, so it uses `TN_SHELL_PYTHON` (split on whitespace), else
  `sh $TN_SHELL_LAUNCHER` (tn-launch sets it to itself, so the install is resolved exactly as for
  the Python bridge, PATH probe and source checkout included), else `telemetry-nerd`.
- no `--ui-dir`: Python passes its `default_ui_dir()`, which the spawned CLI computes identically.
- a spawned process that exits non-zero before it is healthy (no Python install, bad flag) is
  reported at once instead of after the full 15 s.
- no TLS in the HTTP client (reqwest without a TLS backend): an `https://` `TN_DAEMON_URL` is
  "not healthy". The daemon is loopback HTTP everywhere today.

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

A release asset per platform, downloaded by tn-launch on first use (bridge or `ensure`, never
the per-prompt `pending`), checked against a sha256 pinned **in the plugin tree**
(`scripts/tn-shell.pins`), not against anything fetched from the release page: the plugin's
own files are already trusted code (tn-launch runs from them), so the pin anchors the binary to
the same trust. The release's own `tn-shell.pins` asset is what gets copied into the tree.

Targets (asset `tn-shell-<target>`, a bare static executable):

| uname | target |
| --- | --- |
| Linux x86_64 | `x86_64-unknown-linux-musl` |
| Linux aarch64/arm64 | `aarch64-unknown-linux-musl` |
| Darwin arm64 | `aarch64-apple-darwin` |
| Darwin x86_64 | `x86_64-apple-darwin` |

musl (static, no glibc floor) works out of the box: no C dependencies, no TLS, so no
`musl-tools` either (checked: `rustup target add x86_64-unknown-linux-musl` and `cargo build
--release --locked --target x86_64-unknown-linux-musl` give an 11.8 MB static-pie, 4.6 MB
gzipped, that passes the black-box tests). musl's allocator is slower than glibc's; irrelevant
for the bridge and hooks, worth a look (or `mimalloc`) before `serve` ships that way. Download:
`curl` or `wget` (`TN_SHELL_DOWNLOAD_TIMEOUT`, 30 s), sha256 via `sha256sum`, `shasum -a 256` or
`openssl`; written to `<cache>/<sha256>/tn-shell.part.<pid>`, verified, then `mv`ed into place
(racing sessions are fine). `TN_SHELL_DOWNLOAD=0` disables it; `TN_SHELL_RELEASE_URL` (default
`https://github.com/Fewbytes/telemetry-nerd/releases/download`) and `TN_SHELL_PINS` override the
source and pin file (tests use `file://`).

### Release workflow change (to apply to `.github/workflows/release.yml`)

A `shell` job beside `wheel` (after `ci`), and the assets on the release:

```yaml
  shell:
    name: tn-shell (${{ matrix.target }})
    needs: [prepare, ci]
    strategy:
      matrix:
        include:
          - { target: x86_64-unknown-linux-musl, os: ubuntu-latest }
          - { target: aarch64-unknown-linux-musl, os: ubuntu-24.04-arm }
          - { target: aarch64-apple-darwin, os: macos-latest }
          - { target: x86_64-apple-darwin, os: macos-latest }
    runs-on: ${{ matrix.os }}
    permissions:
      contents: read
      id-token: write       # attest-build-provenance
      attestations: write
    steps:
      - uses: actions/checkout@v7
        with:
          ref: ${{ needs.prepare.outputs.sha }}
      - name: Toolchain (the line image pins the same version)
        run: rustup toolchain install stable --profile minimal --target ${{ matrix.target }}
      - name: Build
        run: |
          cargo build --release --locked --target ${{ matrix.target }} \
            --manifest-path rust/tn-shell/Cargo.toml
          cp rust/tn-shell/target/${{ matrix.target }}/release/tn-shell tn-shell-${{ matrix.target }}
          ./tn-shell-${{ matrix.target }} --version   # x86_64-apple-darwin runs under Rosetta
      - uses: actions/attest-build-provenance@v3
        with:
          subject-path: tn-shell-${{ matrix.target }}
      - uses: actions/upload-artifact@v7
        with:
          name: tn-shell-${{ matrix.target }}
          path: tn-shell-${{ matrix.target }}
          if-no-files-found: error
```

In `github-release`: `needs: [prepare, tag, wheel, shell]`, then before `gh release create`:

```yaml
      - uses: actions/download-artifact@v7
        with:
          pattern: tn-shell-*
          path: shell
          merge-multiple: true
      - name: Pins for scripts/tn-shell.pins
        env:
          TAG: ${{ needs.prepare.outputs.tag }}
        run: |
          set -euo pipefail
          cd shell
          for f in tn-shell-*; do
            echo "${TAG#v} ${f#tn-shell-} $(sha256sum "$f" | cut -d ' ' -f 1)"
          done > ../tn-shell.pins
          cat ../tn-shell.pins
```

and add `shell/tn-shell-* tn-shell.pins` to the `gh release create` file list.

`docs/release.md`, step 6 (the post-release `-dev` bump): also download the release's
`tn-shell.pins` into `scripts/tn-shell.pins`
(`gh release download vX.Y.Z -p tn-shell.pins -D scripts --clobber`). From then on the plugin
pins that binary; a master snapshot uses the last release's shell, which is fine because the shell
takes its tool list from the daemon. Users can check provenance with
`gh attestation verify <binary> --repo Fewbytes/telemetry-nerd`.

## Black-box checks

```bash
cargo test && cargo clippy -- -D warnings
# unit tests that use `live_daemon` then run through the shell, plus the stdio bridge tests
# test_rust_shell.py also covers autostart (real daemons), concurrent starts and hook parity
TN_TEST_SHELL=$PWD/$B uv run pytest tests/unit/test_rust_shell.py tests/unit/test_bridge.py \
  tests/unit/test_api.py tests/unit/test_hook_commands.py
# Playwright e2e with the shell on the daemon port
cd ui && npx playwright test -c playwright.rust-shell.config.ts
# startup, per-request overhead, RSS
uv run python rust/tn-shell/bench/bench.py --shell $B
```
