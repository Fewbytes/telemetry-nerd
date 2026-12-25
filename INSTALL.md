# INSTALL.md — Telemetry Nerd install runbook for agents

Audience: an AI coding agent installing Telemetry Nerd for a user, non-interactively.
Every step below has a literal command and a literal expected output to check. If an
actual output doesn't match, stop and use the matching entry in **Troubleshooting**
instead of guessing.

This is the agent runbook. `docs/install.md` is the reference (every option, the launcher's
resolution order, the variables, the container); link the user there if they want to read
more. `README.md` has a short human-facing "Getting started" section that stays consistent
with this file but does not duplicate its detail.

Telemetry Nerd is one program, the `telemetry-nerd` binary: the daemon (workspace UI, HTTP API,
MCP), the stdio bridge Claude Code talks to and the plugin hooks. It needs no Python, no Node
and no package manager. Python is optional: the **compute** package adds the statistical models
and Claude's analysis code (step 4), and only the user decides to install it.

Do not improvise flags, URLs, or paths not shown here. Do not pass secrets as CLI
arguments or tool call arguments — see step 5. **Never install Python, uv or the compute
package without the user's explicit yes** (step 4 says how to ask).

---

## 0. Prerequisites check

```bash
claude --version
```
Expected: a line like `2.x.y (Claude Code)`. Required for the plugin and MCP registration.

```bash
uname -sm
```
Expected: one of `Linux x86_64`, `Linux aarch64` (or `arm64`), `Darwin arm64`, `Darwin x86_64`.
Release binaries exist for those four only (Linux ones are static: any distribution, any libc).
Anything else (Windows, 32-bit): stop, only the container (path C) can work, through a Linux VM.

For the manual download (path B) only:

```bash
command -v curl && (command -v sha256sum || command -v shasum)
```
Expected: two paths. On macOS `shasum` stands in for `sha256sum`.

For the container (path C) only:

```bash
docker --version || podman --version
```
Expected: a version line from whichever is installed. Either works; examples below use
`docker`, substitute `podman` 1:1.

---

## 1. Choose an install path

- **Plugin** (path A, default): the Claude Code plugin gets the binary itself. Use this unless
  the user asks otherwise.
- **Manual binary** (path B): download and check the binary by hand, then tell the plugin
  where it is. For an offline machine, a pinned binary outside Claude Code's cache, or a plain
  MCP registration without the plugin (step 3b).
- **Container** (path C): `ghcr.io/fewbytes/telemetry-nerd` (`linux/amd64`, `linux/arm64`) with
  the binary and compute in one image, published on version tags (`X.Y.Z`, `X.Y`, `latest`; the
  `-full` variants add scipy, statsmodels, scikit-learn, ruptures and PyWavelets for Claude's
  analysis code). For a host that should run nothing but a container runtime.

All paths end with the data source connect (step 5) and the verification (step 6).

---

## 2A. Path A — the Claude Code plugin

The user runs these inside a Claude Code session (slash commands, not shell commands):

```
/plugin marketplace add Fewbytes/telemetry-nerd
/plugin install telemetry-nerd@telemetry-nerd
```
Expected: Claude Code reports the plugin installed and lists `telemetry-nerd` under installed
plugins.

Nothing else to install. The plugin finds the binary through `scripts/tn-launch`: the npm
platform package Claude Code installs with the plugin (when `npm` is on `PATH`), else a
download on first use into `${CLAUDE_PLUGIN_DATA}/bin/<sha256>/`, checked against the sha256
pinned in the plugin (about 75 MB from `github.com`; needs `curl` or `wget` and `sha256sum`,
`shasum` or `openssl`).

Start a new Claude Code session. Expected in its startup context, one of:
- `Telemetry Nerd workspace: http://127.0.0.1:7070` — the daemon runs; go to step 5.
- `Telemetry Nerd: downloading the telemetry-nerd vX.Y.Z binary (first use, about 75 MB) into
  <dir>. ...` — the first-use download runs in the background; the MCP tools appear when it is
  done (the MCP server waits up to 120 s). Start one more session afterwards: it must print the
  `Telemetry Nerd workspace:` line.
- `Telemetry Nerd is not available. telemetry-nerd launcher: ...` — see Troubleshooting
  "launcher: no binary".

The daemon listens on `127.0.0.1:7070` (`TN_PORT`) and keeps its data in
`~/.local/share/telemetry-nerd` (`TN_DATA_DIR`).

## 2B. Path B — manual binary

Set the version (the latest release, from <https://github.com/Fewbytes/telemetry-nerd/releases>)
and the target for this machine (`uname -sm` from step 0: `Linux x86_64` →
`x86_64-unknown-linux-musl`, `Linux aarch64`/`arm64` → `aarch64-unknown-linux-musl`,
`Darwin arm64` → `aarch64-apple-darwin`, `Darwin x86_64` → `x86_64-apple-darwin`):

```bash
v=X.Y.Z  t=x86_64-unknown-linux-musl
base=https://github.com/Fewbytes/telemetry-nerd/releases/download/v$v
curl -fLO "$base/telemetry-nerd-$t" -fLO "$base/tn-shell-$t" -fLO "$base/telemetry-nerd.pins" -fLO "$base/tn-shell.pins"
grep " $t " telemetry-nerd.pins tn-shell.pins
sha256sum "telemetry-nerd-$t" "tn-shell-$t"     # macOS: shasum -a 256 ...
```
Expected: `grep` prints two lines `<pins file>:X.Y.Z <target> <hash>`, and `sha256sum` prints the
same two hashes. If a hash differs: delete the files and stop (Troubleshooting "sha256
mismatch"). Optionally, `gh attestation verify "telemetry-nerd-$t" --repo Fewbytes/telemetry-nerd`
prints `✓ Verification succeeded!`.

```bash
mkdir -p ~/.local/bin
install -m 755 "telemetry-nerd-$t" ~/.local/bin/telemetry-nerd
install -m 755 "tn-shell-$t" ~/.local/bin/tn-shell
~/.local/bin/telemetry-nerd --version
```
Expected: `telemetry-nerd X.Y.Z`. On macOS, if it is killed or refused instead:
`xattr -d com.apple.quarantine ~/.local/bin/telemetry-nerd ~/.local/bin/tn-shell` and retry.

For the plugin: install it as in 2A, and set `TN_BIN=$HOME/.local/bin/telemetry-nerd` (an
absolute path) in the environment Claude Code starts with (the user's shell profile). With
`TN_BIN` set the plugin never downloads. To run the daemon without the plugin:

```bash
telemetry-nerd serve
```
Expected (stays in the foreground): a log line containing
`telemetry-nerd: workspace UI at http://127.0.0.1:7070, MCP at http://127.0.0.1:7070/mcp`.
`telemetry-nerd health` then prints `ok: http://127.0.0.1:7070`.

## 2C. Path C — container

```bash
docker pull ghcr.io/fewbytes/telemetry-nerd:latest
```
Expected: ends with `Status: Downloaded newer image for ghcr.io/fewbytes/telemetry-nerd:latest`
(or `Image is up to date`). If it fails with `manifest unknown` / `not found`, build it from a
checkout instead (`docker build -t telemetry-nerd:dev .`, with podman add `--format docker`; a
cold build compiles DuckDB and takes tens of minutes) and use `telemetry-nerd:dev` below.

```bash
docker run -d --name telemetry-nerd -p 127.0.0.1:7070:7070 -v tn-data:/data \
  -e TN_SOURCE_URL="${TN_SOURCE_URL:-http://host.docker.internal:8428}" \
  ghcr.io/fewbytes/telemetry-nerd:latest
```
Expected: a single 64-character container ID; nonzero exit = failure.

```bash
docker ps --filter name=telemetry-nerd --format '{{.Status}}'
```
Expected: a line starting with `Up` (after the 10 s start period, `Up ... (healthy)`).

Use `:latest-full` instead if the user wants Claude's analysis code to use scipy, statsmodels,
scikit-learn, ruptures or PyWavelets (nothing can be installed at runtime). Pin a version
(`X.Y.Z`) for anything long-lived.

Notes:
- All state lives in `/data`: always mount a volume there (`-v tn-data:/data`) or it is lost
  with the container. One daemon per volume. Upgrades, backups, bind mounts and uids:
  [docs/install.md](docs/install.md#data-volume).
- The port is published on loopback only (`-p 127.0.0.1:7070:7070`), and the daemon accepts only
  `127.0.0.1`/`localhost`/`[::1]` as Host. Never publish it on another interface: there is no
  authentication.
- A source on the Docker host: `http://host.docker.internal:8428` (Docker Desktop, Podman); on
  Linux Docker Engine add `--add-host=host.docker.internal:host-gateway`.

For the plugin with this container: install it as in 2A, and set **one** of these in the
environment Claude Code starts with:
- `TN_CONTAINER=telemetry-nerd` — the launcher runs the bridge and hooks inside the container
  (`podman exec -i`, or `docker` with `CONTAINER=docker`) and downloads nothing.
- `TN_DAEMON_URL=http://127.0.0.1:7070` — the plugin's own binary (2A) runs the bridge on the
  host and talks to the container; it never starts a local daemon.

---

## 3. MCP registration

### 3a. Via the plugin (paths A, B, C)

Done by the plugin install: its `plugin.json` registers the MCP server
(`sh ${CLAUDE_PLUGIN_ROOT}/scripts/tn-launch bridge`) and the `SessionStart` / `UserPromptSubmit`
hooks (`tn-launch ensure` / `tn-launch pending`). Nothing to run.

### 3b. Manual registration (no plugin)

Only if the user explicitly wants the MCP server without the plugin (no slash commands, no
hooks: messages typed in the workspace UI then reach Claude only when it calls a tool). Needs
the binary from path B:

```bash
claude mcp add telemetry-nerd -e TN_SOURCE_URL=http://127.0.0.1:8428 -- "$HOME/.local/bin/telemetry-nerd" bridge
```
Expected: `Added stdio MCP server telemetry-nerd to local config`. The bridge starts the daemon
when none runs. Check:

```bash
claude mcp list
```
Expected: a line containing `telemetry-nerd` and `✓ Connected`.

---

## 4. Compute (optional; the user decides)

Without compute every tool works except the models (`analyze`, `spectrum`, `fleet`,
`compare_seasonal`, `check_littles_law`, `binding_verdict`, `operating_profile`, normal bands)
and Claude's analysis code (`run_code`). Those answer `compute_unavailable` with
`reason: not_installed` and the install command. **Ask the user** whether to install it; do not
install it, uv or Python on your own. It needs uv and Python >= 3.12 (uv fetches Python if the
user has none: that is part of what they agree to).

If the user says yes and has uv (`uv --version` prints `uv 0.x.y`), install the compute release
that matches the daemon exactly. The daemon's version is `"version"` in
`curl -s http://127.0.0.1:7070/api/health` (or `telemetry-nerd --version`):

```bash
v=X.Y.Z
base=https://github.com/Fewbytes/telemetry-nerd/releases/download/v$v
uv tool install -c "$base/constraints.txt" "$base/telemetry_nerd_compute-$v-py3-none-any.whl"
```
Expected: ends with `Installed 1 executable: telemetry-nerd-compute`.

```bash
telemetry-nerd-compute --version --json
```
Expected: one JSON line with `"package":"telemetry-nerd-compute"` and `"version":"X.Y.Z"` (the
daemon's). The running daemon finds it within 10 s, no restart: `/api/health` then shows
`"compute":{"state":"idle",...}` (`"ready"` while a worker runs). The
`analysis` extra (scipy, statsmodels, ...) and the container's compute: docs/install.md#compute.

---

## 5. Data source connect

Metrics come from a Prometheus-compatible source (Prometheus, VictoriaMetrics, Thanos,
Mimir, or a Grafana datasource proxy) or Elasticsearch/OpenSearch. Connect it with the
`source_connect` MCP tool from a Claude Code session with the `telemetry-nerd` MCP server
(step 3).

**No source available yet / just verifying the install** — connect a public demo
source by name (no URL, no auth, already in the registry):

```
source_connect(name="grafana-play")
```
Expected return: `{"source": {"name": "grafana-play", ...}, "status": {"reachable": true, ...}}`.

**User's own source** — concrete example against a local VictoriaMetrics on the
default port:

```
source_connect(
  name="prod",
  url="http://127.0.0.1:8428",
  flavor="victoriametrics"
)
```
`resolution` is measured from the series' scrape spacing (median sample spacing per job,
the coarsest job's when they differ); pass e.g. `resolution="15s"` only to override it.
`source_status` shows the resolution in use and where it came from.
Expected return: `{"source": {"name": "prod", "url": "http://127.0.0.1:8428", "flavor": "victoriametrics", ...}, "status": {"reachable": true, ...}}`.
If `status.reachable` is `false`, see Troubleshooting "source_connect unreachable".

Rules, not suggestions:
- `flavor` is `"victoriametrics"` (enables MetricsQL `rollup()`) or `"prometheus"`
  (also correct for Thanos/Mimir/vanilla Prometheus). Elasticsearch/OpenSearch:
  docs/install.md#elasticsearch--opensearch.
- `url` is the API base **without** `/api/v1` (e.g. `http://prometheus:9090`, a VM
  `/select/0/prometheus` path, or `https://<grafana>/api/datasources/proxy/uid/<uid>`).
- **Never** pass a token/password as a tool argument. If the source needs auth, ask
  the user to put the secret in a file and pass `auth_file=<absolute path>` (read
  immediately, no restart needed), or set an environment variable on the daemon and
  pass `auth_env=<VAR_NAME>` (needs a daemon restart if set after the daemon started).
  `auth_scheme` is `"bearer"` (default) or `"basic"` (value `"user:pass"`).
- Connecting to a shared/public server: lower `max_concurrency` (default 4), raise
  `min_interval` (e.g. `"500ms"`) and `timeout` (e.g. `"60s"`) to be polite.
- To reconnect/change settings for a name that already exists, pass `replace=true`.

---

## 6. Verification

Run every check below. All must pass for the install to count as successful.

**6.1 Daemon HTTP health**:
```bash
curl -s http://127.0.0.1:7070/api/health
```
Expected: one JSON object starting `{"ok":true,"version":"X.Y.Z","commit":"...","last_seq":<integer>,`
and with a `"compute"` block: `"state":"not_installed"` without compute is fine; with step 4
done it is `"idle"` or `"ready"`.

**6.2 Workspace UI loads**:
```bash
curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:7070/
```
Expected: `200`.

**6.3 MCP server responds** (inside a Claude Code session, step 3):
```
source_list()
```
Expected return: `{"sources": [...]}`. After step 5 it must include the entry you connected,
e.g. `{"sources": [{"name": "grafana-play", ...}]}`.

**6.4 Source connect round-trip** (if step 5 was run):
```
source_status(name="grafana-play")
```
Expected return: `{"reachable": true, ...}` (no `error` key).

**6.5 Container health (path C only)**:
```bash
docker inspect --format '{{.State.Health.Status}}' telemetry-nerd
```
Expected: `healthy` (allow the 10 s start period first).

If all pass: report success, including the path (A/B/C), whether compute was installed (or
declined), and whether a data source was connected. If any fails: do not report success — go to
Troubleshooting.

---

## 7. Troubleshooting

**launcher: no binary** — the session context or the MCP server's stderr says
`telemetry-nerd launcher: <why>. To install it by hand: ...`. The plugin found no binary and
could not download one (`<why>` names the cause: no release for this platform, `TN_DOWNLOAD=0`,
the download failed). Do path B and set `TN_BIN`; on a machine without internet access copy the
binary in by other means and set `TN_BIN` and `TN_DOWNLOAD=0`.

**The first-use download fails or never finishes** — read
`${CLAUDE_PLUGIN_DATA}/bin/download.log` (the plugin's data dir; Claude Code's
`~/.claude/plugins/data/telemetry-nerd-telemetry-nerd/` for a marketplace install). Usual
causes: no `curl`/`wget`, a proxy blocking `github.com` / `release-assets.githubusercontent.com`
/ `objects.githubusercontent.com`, a slow link (raise `TN_DOWNLOAD_TIMEOUT`, seconds, default
120). Or skip the download: path B with `TN_BIN`.

**sha256 mismatch** — the launcher (`sha256 mismatch for <url>`) or your own `sha256sum` (2B)
saw a file that is not the pinned release. Do not use it: delete it and retry once; if it
persists, a proxy or mirror is altering downloads (or `TN_RELEASE_URL` points at the wrong
mirror). Report it to the user rather than working around it.

**`telemetry-nerd: command not found`** (path B) — `~/.local/bin` is not on `PATH`. Use the full
path (`~/.local/bin/telemetry-nerd`), or add `~/.local/bin` to `PATH` in the user's shell
profile. `TN_BIN` must be an absolute path either way.

**`telemetry-nerd serve` exits with `cannot bind 127.0.0.1:7070`** — another process (often an
already running daemon) holds the port. `curl -s http://127.0.0.1:7070/api/health`: if it
answers `"ok":true`, a daemon is already up — use it. Otherwise free the port or run on another
one (`TN_PORT=7071`, the same in Claude Code's environment).

**Upgrading from the Python install (0.1, 0.2)** — the old `telemetry-nerd` from
`uv tool install` is replaced by the binary: `uv tool uninstall telemetry-nerd` (so the old CLI
on `PATH` cannot confuse anyone), then install as above. The data dir
(`~/.local/share/telemetry-nerd`) carries over: workspaces, panels, findings and the catalog are
migrated in place. If the daemon log says `series.duckdb cannot be used (...): moved to
.../series.duckdb.pre-0.3`, the series cache could not be read; panels show missing data until
their queries run again, and the `.pre-0.3` file can be deleted once the user is happy.

**`compute_unavailable`** — the tool result's `reason` says why: `not_installed` (step 4 not
done, or `telemetry-nerd-compute` neither on `PATH` nor in `~/.local/bin`), `version_mismatch`
(the compute version differs from the daemon's: reinstall step 4 with the daemon's version),
`disabled` (`TN_COMPUTE=off`), `crashed` / `crash_loop` / `timeout` (see
`~/.local/share/telemetry-nerd/compute.log`). Every other tool keeps working.

**`docker pull ...` → `manifest unknown` / `not found`** — no version tag has been
published yet. Build locally instead (2C).

**`docker run` container exits immediately / `docker ps` shows no entry** — `docker logs
telemetry-nerd`. Common cause: port 7070 in use on the host; remap with
`-p 127.0.0.1:7071:7070` and use that port in step 6's URLs.

**`docker inspect ... Health.Status` stays `starting` or never becomes `healthy`** — wait past
the 10 s start period, then re-run. With Podman, an image built without `--format docker` has no
`HEALTHCHECK`: rebuild with `podman build --format docker -t <image> .`.

**`curl http://127.0.0.1:7070/api/health` connection refused** — the daemon isn't running.
Plugin: open a new Claude Code session (the `SessionStart` hook starts it) and read the
`Telemetry Nerd` line of its startup context; the daemon's own log is
`~/.local/share/telemetry-nerd/daemon.log`. Path B: run `telemetry-nerd serve` in the foreground
and read its output. Path C: `docker ps` and `docker logs telemetry-nerd`.

**MCP server not available in Claude Code (`source_list` etc. not callable)** —
`/plugin list` (3a) or `claude mcp list` (3b) to confirm registration; if registered but tools
are missing, the bridge failed to start. Run the launcher by hand from the plugin's directory:
`sh <plugin root>/scripts/tn-launch bridge </dev/null` — its stderr names the problem (no binary,
download failed, daemon not healthy at `TN_DAEMON_URL`).

**`source_connect` unreachable** — `status.reachable` is `false` or the tool raises.
Check:
1. `url` has no trailing `/api/v1` and no trailing slash mismatch.
2. The source is reachable from where the daemon runs: from the daemon's host/container,
   `curl -s <url>/api/v1/query?query=up | head -c 200` should return JSON, not a connection
   error. In path C, `127.0.0.1` inside the container is the container itself — use
   `host.docker.internal` (or `--add-host`) to reach the Docker host.
3. `flavor` matches the server (VictoriaMetrics needs `"victoriametrics"` to use
   `rollup()`; everything else, including Thanos/Mimir, is `"prometheus"`).
4. If auth is required and `auth_env` was used, the daemon must be restarted after the
   env var was set for it to pick up the new variable.

**Plugin starts but talks to the wrong daemon (path C)** — confirm `TN_DAEMON_URL` /
`TN_CONTAINER` is set in the environment Claude Code was launched from (not just the current
shell), then restart the Claude Code session so the bridge picks it up.

**Version check / "which version did I install"**:
```bash
curl -s http://127.0.0.1:7070/api/health
```
The `"version"` field is authoritative for the daemon actually serving (plugin binary, manual
binary or container); `telemetry-nerd --version` names a binary on disk.
