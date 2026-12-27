# Installing Telemetry Nerd

Telemetry Nerd is one program, the `telemetry-nerd` binary: the daemon (workspace UI, HTTP API,
MCP), the stdio bridge Claude Code talks to, and the plugin hooks. It needs nothing else to run.
Python is optional: the **compute** package adds the statistical models and Claude's own analysis
code (tier 2). Three ways to run it:

1. [The binary](#telemetry-nerd-the-binary): through the Claude Code plugin (it fetches the
   binary itself), or downloaded by hand.
2. [Compute](#compute) (optional): `uv tool install` the compute package, any time; the running
   daemon finds it on the next call.
3. [The container image](#container-podman-or-docker): the binary and compute in one image.

## Telemetry Nerd (the binary)

Release binaries exist for Linux x86_64 and arm64 (static, any distribution and libc) and macOS
Intel (x86_64) and Apple silicon (arm64). Windows is not supported.

### With the Claude Code plugin

```text
/plugin marketplace add Fewbytes/telemetry-nerd
/plugin install telemetry-nerd@telemetry-nerd
```

That is all: the plugin gets the binary for your platform itself, in one of two ways.

- **npm platform package.** When Claude Code copies the plugin into its cache it installs the
  plugin's npm dependencies (it needs `npm` on your `PATH`; install scripts never run). The
  plugin lists one package per platform (`@fewbytes/telemetry-nerd-linux-x64`, `-linux-arm64`,
  `-darwin-x64`, `-darwin-arm64`) as optional dependencies, so npm installs only yours, pinned by
  the plugin's `package-lock.json`. Each holds the release's `telemetry-nerd` and `tn-shell`
  byte for byte.
- **Download on first use.** Without npm (or for a plugin loaded in place, or a failed install),
  the first session downloads the release binaries into
  `${CLAUDE_PLUGIN_DATA}/bin/<sha256>/` (kept across plugin updates, removed on uninstall) and
  checks each against the sha256 pinned in the plugin's own `scripts/telemetry-nerd.pins` and
  `scripts/tn-shell.pins`, never against the release page. The `SessionStart` hook starts the
  download in the background and says so; the MCP server waits for it (up to
  `TN_DOWNLOAD_TIMEOUT`, 120 s) and its tools appear when it is done. The download is about
  75 MB from `github.com` (redirected to `release-assets.githubusercontent.com` or
  `objects.githubusercontent.com`); `curl` or `wget` and `sha256sum`, `shasum` or `openssl` must
  be installed. Hosts the plugin reaches are listed in its `plugin.json` (`network.hosts`).

Everything starts through one launcher, `scripts/tn-launch` (POSIX `sh`), which uses the first
of:

1. `TN_BIN`: a path to a `telemetry-nerd` binary.
2. With `TN_USE_SOURCE=1`, a source checkout's build at the plugin root
   (`rust/target/release/telemetry-nerd`).
3. `TN_CONTAINER=<name>`, with `podman` (or `docker`, with `CONTAINER=docker`) on `PATH`: runs
   `telemetry-nerd` inside that running container (see
   [Plugin against a container daemon](#plugin-against-a-container-daemon)).
4. The npm platform package: `<plugin root>/node_modules/@fewbytes/telemetry-nerd-<os>-<cpu>/bin/`.
5. The pinned download, if it is there.
6. A source checkout's build, when nothing is pinned for this platform.
7. The pinned download, fetched now (`ensure` starts it in the background, `bridge` waits or
   fetches it, the per-prompt `pending` hook never does and stays silent).
8. Otherwise an error with the manual steps below: the MCP server exits 127 with them on
   stderr, and the `SessionStart` hook prints them as session context.

`tn-shell`, a small executable that only runs the bridge and the hooks, sits beside
`telemetry-nerd` and runs those three; it starts the daemon from the `telemetry-nerd` next to it.
Without it, `telemetry-nerd` runs them itself. A daemon already running elsewhere: set
`TN_DAEMON_URL` and nothing is started.

| Variable | Default | Meaning |
|---|---|---|
| `TN_BIN` | | the `telemetry-nerd` binary to run (resolution step 1) |
| `TN_USE_SOURCE` | | `1`: prefer a source checkout's `rust/target/release` build |
| `TN_CONTAINER` | | run inside this container (step 3); `CONTAINER=docker` for docker |
| `TN_DAEMON_URL` | | use this daemon; never autostart one |
| `TN_DOWNLOAD` | `1` | `0`: never download (offline machines; use `TN_BIN`) |
| `TN_DOWNLOAD_TIMEOUT` | `120` | seconds the MCP server waits for the first download |
| `TN_RELEASE_URL` | `https://github.com/Fewbytes/telemetry-nerd/releases/download` | where the release assets are fetched from (a mirror) |

The daemon the plugin starts listens on `TN_PORT` (default 7070) and keeps its data in
`TN_DATA_DIR` (default `~/.local/share/telemetry-nerd`); see [Data and sources](#data-and-sources).

### By hand

Download the binary for your platform from the [releases](https://github.com/Fewbytes/telemetry-nerd/releases) and check it, then put it
on your `PATH`:

```bash
v=X.Y.Z  t=x86_64-unknown-linux-musl   # aarch64-unknown-linux-musl, x86_64-apple-darwin, aarch64-apple-darwin
base=https://github.com/Fewbytes/telemetry-nerd/releases/download/v$v
curl -fLO "$base/telemetry-nerd-$t" -fLO "$base/telemetry-nerd.pins"
grep " $t " telemetry-nerd.pins; sha256sum "telemetry-nerd-$t"   # shasum -a 256 on macOS: same hash
gh attestation verify "telemetry-nerd-$t" --repo Fewbytes/telemetry-nerd   # optional: built by the Release workflow
install -m 755 "telemetry-nerd-$t" ~/.local/bin/telemetry-nerd
telemetry-nerd serve        # UI + API + MCP at http://127.0.0.1:7070
```

For the plugin, set `TN_BIN=~/.local/bin/telemetry-nerd` in the environment Claude Code starts
with (and `tn-shell-$t` beside it as `tn-shell`, if you want the faster hooks). A browser download
on macOS is quarantined: `xattr -d com.apple.quarantine ~/.local/bin/telemetry-nerd`.
`telemetry-nerd health` exits 0 when the daemon answers `/api/health`.

From a source checkout: `cd ui && npm ci && npm run build` (the UI is embedded at build time),
then `cargo build --release --locked --manifest-path rust/Cargo.toml -p tn-daemon`; the binary is
`rust/target/release/telemetry-nerd` (the plugin uses it with `TN_USE_SOURCE=1`, or when nothing
is pinned).

### Data and sources

Data lives in `$TN_DATA_DIR` (default `$XDG_DATA_HOME/telemetry-nerd`, i.e.
`~/.local/share/telemetry-nerd`). A data dir the Python daemon (0.1, 0.2) used carries over:
`workspace.db` and `catalog.db` are read and migrated in place, and `series.duckdb` (the series
cache and the datasets panels draw) is kept when the binary's DuckDB reads it, as it reads the
files of DuckDB 1.5 and 2.0. A `series.duckdb` it cannot use is renamed `series.duckdb.pre-0.3`
(logged once) and an empty one started: the workspaces, panels and catalog stay, and panels show
missing data until their queries run again. Point the daemon at a metrics source with `TN_SOURCE_URL` (default
`http://127.0.0.1:8428`) and `TN_SOURCE_FLAVOR` (`victoriametrics` | `prometheus` |
`elasticsearch` | `opensearch`; the last two need `index_pattern` and `time_field` too, so they're
normally set up with the `source_connect` tool at runtime rather than these env vars — see
below).

#### Elasticsearch / OpenSearch

`source_connect(url=..., flavor="elasticsearch", index_pattern=..., time_field=...)` (same for
`"opensearch"`: one adapter serves both, since OpenSearch's search API is a wire-compatible
fork). Direct HTTP connection to the cluster. If you have a Kibana in front of the cluster,
`source_discover_kibana(url=...)` is an optional discovery shortcut: it lists the index patterns
Kibana knows about (with their configured time field, when set) so you can read off
`index_pattern`/`time_field` before calling `source_connect` — Kibana is only consulted for
discovery, queries still go straight to Elasticsearch/OpenSearch. Requirements:

Also connectable through a Grafana datasource proxy: `source_connect(name=..., grafana=...,
uid=...)` detects an Elasticsearch/OpenSearch datasource the same way it detects Prometheus-
compatible ones, reading `index_pattern`/`time_field` off the datasource's own Grafana config
(jsonData `database`/`timeField`) instead of taking them as arguments. This exists because some
Grafana ES/OpenSearch proxies (e.g. CERN's `monit-grafana-open`) reject a raw `POST
/<index>/_search` through the proxy with 403 ("posts not allowed ... except on /_msearch") —
queries made this way go through Elasticsearch's `_msearch` multi-search endpoint instead, the
only one such proxies pass through. Grafana does not reliably distinguish Elasticsearch from
OpenSearch in a datasource's jsonData, so this defaults to `elasticsearch` when it can't tell.

- `index_pattern`: the indices to read (e.g. `access-logs-*`), and `time_field`: the date field
  documents are bucketed by (e.g. `@timestamp`) — both required, with no default.
- Auth: `auth_scheme` accepts `bearer`, `basic` (`user:pass`), `apikey` (an Elasticsearch API
  key, used verbatim as `Authorization: ApiKey <secret>`) or `sigv4` (for Amazon OpenSearch
  Service). The first three take the secret by reference (`auth_file` or `auth_env`), never as a
  tool argument. `sigv4` takes no `auth_file`/`auth_env`: credentials come from the standard AWS
  credential chain (`AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`/`AWS_SESSION_TOKEN`, the shared
  config/credentials files, or an instance/task role) instead of this project's single-secret
  model, and it needs `auth_region` (e.g. `us-east-1`). Each request is signed individually
  (service `es`) rather than carrying a static header, since the signature covers the method,
  url and body of that request.
- Supported versions: Elasticsearch ≥ 7.10, OpenSearch ≥ 1.0.

Claude queries it in Elasticsearch's own Query DSL (a `query` filter plus one metric
aggregation, optionally grouped by one `terms` field) rather than through any PromQL
translation — covering request-rate, latency (mean/min/max via `stats`, or a TDigest
`percentile`) and distribution queries, and `check_littles_law` with a separate
`concurrency_source` for the in-flight level: a PromQL gauge, or an ES `stats` query on an
in-flight field whose per-step mean is the total in flight. Grouping across the two sources
maps names: `by=["host.name=instance"]` (ES field = the gauge's label). Concurrency can also be
derived from access logs with the `in_flight` form (each document spans its duration; `unit` and
`timestamp: start|end` are required; at most 100 000 documents per query, refused above). It is
a dataset of its own, and a Little's law concurrency only from an instrument independent of the
arrival and latency signals: from the same documents the check would be circular, so it is
refused.

Operating profiles and normal-band overlays work on ES sources too: `rate`/`value_count`/`sum`
aggregations profile as rates, `stats` as a level, and a single `percentiles` as a quantile (a
`histogram` or `range` aggregation has no single operating range and is refused — compare
distributions with `query_distribution` instead). There is no PromQL-style rate-window widening:
the query's own bucketing is already the profile's step.

Not yet supported: automatic RED/USE/Little's-law binding suggestions (the suggestion corpus is
PromQL-only; an ECS catalog pack is planned). Full design:
`docs/superpowers/specs/2026-10-07-elasticsearch-opensearch-adapter-design.md`.

#### Your own named sources

`source_connect(name=...)` knows the public demo sources built in. Add your own (a team's, a
workshop's) in `~/.config/telemetry-nerd/sources.toml` (or the file `TN_SOURCES_FILE` names), in
the same format as `src/telemetry_nerd/sources/public-sources.toml`; an entry with a built-in's
name replaces it. The file is read when the daemon starts, and a file that does not validate stops
the daemon with its path in the error.

## Compute

Optional. The models (analyze, spectrum, fleet, compare_seasonal, check_littles_law,
binding_verdict, operating_profile and the analysis panels) and tier-2 code (`run_code`,
`rerun_code`) run in Python, in separate compute worker processes the daemon starts on demand:
`telemetry-nerd-compute`. Without it every other tool works, and a compute tool answers
`compute_unavailable` (`reason: not_installed`) with the install command, which Claude asks you
about before running. Nothing is downloaded: installing Python and the compute package is your
decision.

It needs Python >= 3.12 and [uv](https://docs.astral.sh/uv/). Install the release that matches
the binary (versions must match exactly), with its `constraints.txt`:

```bash
v=X.Y.Z
base=https://github.com/Fewbytes/telemetry-nerd/releases/download/v$v
uv tool install -c "$base/constraints.txt" "$base/telemetry_nerd_compute-$v-py3-none-any.whl"
```

`uv tool install` does not read the project's `uv.lock`: without `-c` it takes the newest
version each dependency's bounds allow, which may be one the tests never ran on. `-c
constraints.txt` pins every dependency to the lock; take both from the same release. From a
source checkout: `uv tool install -c constraints.txt .` (or `uv run telemetry-nerd-compute ...`
with `TN_USE_SOURCE=1`). The wheel is `telemetry_nerd_compute-*.whl`; it installs only the
`telemetry-nerd-compute` script, and building it from git needs no node.

The daemon looks for the worker in this order: `TN_COMPUTE` (a command line; `off` disables
compute), `telemetry-nerd-compute` on `PATH`, `~/.local/bin/telemetry-nerd-compute` (uv's tool
bin dir, often missing from the `PATH` Claude Code starts with) or `$UV_TOOL_BIN_DIR`, and with
`TN_USE_SOURCE=1` a source checkout (`uv run --directory <root> telemetry-nerd-compute`). A
missing install is re-checked every 10 s, so after `uv tool install` the same session's next
`analyze` works, with no restart.

Check an install with `telemetry-nerd-compute --version --json` (version, protocol, schema hash,
Python; it does not import numpy) and the `compute` block of `/api/health` (`state`, `version`,
`python`, `workers`, `reason`).

### Optional `analysis` extra

Tier-2 code (`run_code`, a Python kernel subprocess of the compute install) always has numpy,
polars and duckdb. The `analysis` extra adds pyarrow, scipy, statsmodels, scikit-learn, ruptures
and pywavelets (about 320 MB installed, plus pandas as a statsmodels dependency):

```bash
uv tool install -c "$base/constraints.txt" "telemetry-nerd-compute[analysis] @ $base/telemetry_nerd_compute-$v-py3-none-any.whl"
```

Skip it if you only use the built-in analysis tools; add it for statistical tests, regression,
clustering, change-point detection (ruptures) or wavelets in kernel code. ruptures has no
Python 3.14 wheel yet, so installing the extra on 3.14 compiles it (needs a C compiler).

### Tools by what they need

| Needs | Tools |
|---|---|
| **The binary alone** | `query`, `query_distribution`, `fraction_over`, `split_outcome`, `show` (every plain mark, distribution panels, the indexed view, limits, ghost), `plot_data`, `plot_csv`, `table_import`, `reframe`, `suggest_y_view` (modes not backed by a profile), `annotate`, every `source_*`, `public_sources`, every `catalog_*`, `catalog_scan`, `entities`, `binding_suggest`, `binding_accept`, `show_binding` (role panels, except a Little's law role), `lesson_*`, `lessons_for`, `proposals_list`, `hypothesis_*`, `graph_*`, `finding_create`, `gap_create`, `reply`, `highlight`, `unhighlight`, every `workspace_*`, `panel_*`, `group_*`, `charts_clear`, `code_get` |
| **Compute** | `analyze`, `spectrum`, `compare_seasonal`, `check_littles_law`, `fleet`, `filter`, `binding_verdict`, `operating_profile`, `show_marginal`, `set_overlays` (normal band), `show` with an analysis mark or `compute=["normal"]`, `suggest_y_view` against the profile |
| **Compute, tier 2** | `run_code`, `rerun_code` (plus the `analysis` extra for scipy, statsmodels, scikit-learn, ruptures, pywavelets) |

### How compute runs

The daemon starts workers on demand (one is prewarmed after a session's first query), keeps them
warm, and hands each request its datasets as Arrow IPC files under `$TN_DATA_DIR/compute/`
(exported once per dataset; the worker never opens the daemon's databases). A worker's stderr
goes to `$TN_DATA_DIR/compute.log`. When compute cannot answer, the tool returns
`compute_unavailable` with a `reason` (`not_installed`, `version_mismatch`, `disabled`,
`crashed`, `crash_loop`, `timeout`), what to ask the user, and the tools that work without it.

| Variable | Default | Meaning |
|---|---|---|
| `TN_COMPUTE` | `on` | `off`: agent-only mode (no models); or the worker command line, e.g. `/opt/tn/bin/telemetry-nerd-compute` |
| `TN_COMPUTE_WORKERS` | `min(2, cpus/2)` | worker processes (single-threaded each) |
| `TN_COMPUTE_MEM` | `4g` | per-worker memory cap (RLIMIT_AS, and a cgroup v2 cap where delegated) |
| `TN_COMPUTE_THREADS` | `1` | BLAS / polars threads per worker |
| `TN_COMPUTE_DEADLINE` | `120` | seconds per request (check_littles_law, binding_verdict: 600); past it the worker is killed and respawned |
| `TN_COMPUTE_IDLE` | `900` | seconds before an idle worker exits |
| `TN_COMPUTE_CACHE` | `2g` | input export cache size (LRU) |
| `TN_COMPUTE_SCRATCH` | `$TN_DATA_DIR/compute` | where the exports and request directories live |
| `TN_COMPUTE_ATTACH` | | `unix:PATH`: use a worker started by hand (`telemetry-nerd-compute serve --listen unix:PATH`), for a debugger |

## Container (podman or docker)

### Run the published image

Images are built by CI for `linux/amd64` and `linux/arm64` and pushed to GHCR **only for version
tags** (`v*`; the tag must match the version in `pyproject.toml`). Regular commits never publish
one, so a version that was just tagged may take a few minutes to appear. Tags
(`ghcr.io/fewbytes/telemetry-nerd`):

| Variant | Tags | Contents |
| --- | --- | --- |
| slim | `X.Y.Z`, `X.Y`, `latest` | the `telemetry-nerd` binary (UI embedded) and the compute package in `/opt/venv` with its kernel deps (numpy, polars, duckdb) |
| full | `X.Y.Z-full`, `X.Y-full`, `latest-full` | slim + the `analysis` extra (pyarrow, scipy, statsmodels, scikit-learn, ruptures, pywavelets) |

What is where in the image:

| Path | What |
| --- | --- |
| `/usr/local/bin/telemetry-nerd` | the daemon (`ENTRYPOINT`, `CMD serve`); `HEALTHCHECK` runs `telemetry-nerd health` |
| `/opt/venv` | Python 3.14 and the compute package; `TN_COMPUTE=/opt/venv/bin/telemetry-nerd-compute` (not on `PATH`) |
| `/data` | the volume: all state (`TN_DATA_DIR=/data`) |

Python is not in the daemon's path: a broken venv costs compute only, and `/api/health` says so.
Use slim unless kernel code needs scipy / statsmodels / scikit-learn / ruptures / pywt; use
full when it does (nothing can be pip-installed at runtime: the kernel has no network policy
and the image runs as an unprivileged user).

```bash
podman volume create tn-data            # once; holds all state (see below)
podman run -d --name telemetry-nerd \
  -p 127.0.0.1:7070:7070 \
  -v tn-data:/data \
  -e TN_SOURCE_URL=http://host.containers.internal:8428 \
  ghcr.io/fewbytes/telemetry-nerd:latest
# then browse http://127.0.0.1:7070
```

`docker` works the same (`docker volume create`, `docker run ...`; on Linux use
`--add-host=host.docker.internal:host-gateway` and `http://host.docker.internal:8428` to reach a
source on the host). `latest` moves with every release: pin `X.Y.Z` (or `X.Y` for patch updates)
for anything you keep.

Claude's analysis code (the tier-2 `run_code` tools) runs as Python kernel subprocesses inside
this container; there is no separate sandbox image. The libraries it can import are the ones in the
image, which is the whole difference between the slim and the `-full` variant.

### Data volume

The image contains no data. Everything the daemon writes lives under `/data`
(`TN_DATA_DIR=/data`): the series cache and dataset store (`series.duckdb`), workspaces and
event log (`workspace.db`), the learned metric catalog (`catalog.db`, which can be copied to
another data directory on its own) and `daemon.json`. Always mount a volume there; without
one, state lives in the container's writable layer and is lost with `--rm` or on upgrade.

- **Named volume (recommended):** `-v tn-data:/data`. The engine creates it owned by the
  image's user, so permissions just work.
- **Bind mount:** `-v /path/on/host:/data`. The daemon runs as uid `10001` (user `tn`), so the
  directory must be writable by it: `mkdir -p /path/on/host && sudo chown 10001:10001
  /path/on/host`. Rootless podman maps uids, so use `podman unshare chown 10001:10001
  /path/on/host` instead; on SELinux hosts add `:Z` (`-v /path/on/host:/data:Z`).
- **One daemon per volume.** The databases are single-writer: don't mount the same volume
  into two running containers.
- **Upgrade:** `podman pull ghcr.io/fewbytes/telemetry-nerd:<new>`, stop and remove the old
  container, start the new one with the same `-v tn-data:/data`. State carries over. Switching
  between the slim and `-full` variant is the same operation: the volume is shared.
- **Back up:** stop the container, then
  `podman run --rm -v tn-data:/data -v "$PWD":/backup docker.io/library/busybox tar czf /backup/tn-data.tgz -C /data .`
  (restore with `tar xzf` into an empty volume the same way).
- **Reset:** stop the container and `podman volume rm tn-data`.

### Build locally

```bash
just docker-build                      # CONTAINER=docker just docker-build for docker
just docker-build-full                 # + analysis extra, tagged telemetry-nerd:dev-full
TN_SOURCE_URL=http://host.containers.internal:8428 just docker-run   # uses the tn-data volume
```

- Stages: `ui` (node: `npm ci && npm run build`), `rust` (the pinned Rust toolchain:
  `cargo build --release --locked -p tn-daemon` with `ui/dist` embedded; built from source for
  the image's glibc), `compute` (the wheel into `/opt/venv` under `uv.lock`'s pins, `[analysis]`
  for `-full`), then `python:3.14-slim-trixie` with the binary and the venv. DuckDB is linked
  from its official static library (`scripts/duckdb-lib`), not compiled; on a shared machine pass
  `--build-arg JOBS=3`.
  `--build-arg GIT_SHA=$(git rev-parse --short HEAD)` names the commit in `/api/health`.
- Runs as non-root user `tn` (uid 10001).
- `EXPOSE 7070`; `HEALTHCHECK` runs `telemetry-nerd health`. With podman the image must be
  built with `--format docker` (the recipe does this) or the healthcheck is dropped.
- The build strips debug symbols from native extensions; the slim image has no pyarrow, the
  `-full` one has it without its development files and Flight. Local state (`.tn-data`,
  `*.duckdb`, `*.db`) and build output (`rust/target`, `node_modules`) are excluded by
  `.dockerignore`.
- Env: `TN_SOURCE_URL`, `TN_SOURCE_FLAVOR`, `TN_PORT`, `TN_DATA_DIR`, `TN_HOST`
  (image default `0.0.0.0`), `TN_ALLOWED_HOSTS` (comma-separated extra Host/Origin names),
  `TN_COMPUTE` (`off` for agent-only mode).

### Network security

The daemon has no authentication. Outside the container it binds `127.0.0.1`. Inside the
image `TN_HOST=0.0.0.0` is required (a loopback bind is unreachable through a published
port), but the Host/Origin allowlist (DNS-rebinding and cross-site WebSocket protection) is
**unchanged**: only `127.0.0.1`, `localhost` and `[::1]` are accepted. So publish the port on
loopback (`-p 127.0.0.1:7070:7070`) and browse `http://127.0.0.1:7070`. To reach it by another
name set `TN_ALLOWED_HOSTS=name`, and only then put it behind something that authenticates.

## Claude Code plugin

Install it as above ([With the Claude Code plugin](#with-the-claude-code-plugin)); the launcher
and the binary resolution are described there.

### Commands

| Command | What it does |
|---|---|
| `/telemetry-nerd:start [url\|name]` | One entry point: ensures the daemon, connects your data (Prometheus-compatible URL, a Grafana URL whose datasources are discovered and connected by uid, or a public registry name), learns it, prints the workspace URL, what was learned (metrics, packs, binding suggestions) and the approved lessons that apply. |
| `/telemetry-nerd:connect [url\|name]` | Connect a source and report its status. |
| `/telemetry-nerd:investigate <question>` | Scope the question, record a hypothesis, follow the `triage` skill; claims need evidence. |
| `/telemetry-nerd:open` | Print (and try to open) the workspace UI URL. |
| `/telemetry-nerd:learn [source] [prefix]` | Learn what the source's metrics mean and record it in the catalog. |
| `/telemetry-nerd:wrap` | End of an investigation: propose catalog updates and scoped lessons; you approve, edit or reject them in the UI's Proposals view. |

Commands are namespaced by the plugin name (`/telemetry-nerd:<command>`); Claude Code also
accepts the bare form (e.g. `/start`) when no other plugin claims it.

### Working in this repo as a local checkout (not marketplace-installed)

A marketplace install (`/plugin install telemetry-nerd@telemetry-nerd`) has Claude Code merge
`hooks/hooks.json` and `.mcp.json` for you. Working directly in a source checkout of *this*
repo (e.g. as the `telemetry-nerd@inline` dev loop) only picks up `.mcp.json` automatically —
Claude Code does not merge an unregistered checkout's `hooks/hooks.json`. Without it, the
`UserPromptSubmit` hook that drains queued UI events into context never runs, and workspace
chat messages sit "queued" until something calls `pending` by hand.

Wire it into `.claude/settings.json` yourself, using `$CLAUDE_PROJECT_DIR` (not
`${CLAUDE_PLUGIN_ROOT}`, which only resolves inside an actual plugin context):

```json
{
  "hooks": {
    "SessionStart": [
      { "hooks": [ { "type": "command",
        "command": "sh \"$CLAUDE_PROJECT_DIR/scripts/tn-launch\" ensure", "timeout": 30 } ] }
    ],
    "UserPromptSubmit": [
      { "hooks": [ { "type": "command",
        "command": "sh \"$CLAUDE_PROJECT_DIR/scripts/tn-launch\" pending", "timeout": 10 } ] }
    ]
  }
}
```

### How UI events reach Claude Code

Workspace UI events (questions, verdicts, annotations) reach Claude Code through the
`UserPromptSubmit` hook (`tn-launch pending`): it claims and prints whatever queued since your
last prompt. There is no live push into a Claude Code session; messages wait, marked "queued" in
the UI, until you next send a message in Claude's terminal, and the hook drains them on every
turn. The stdio bridge holds the daemon's `/ws/bridge` socket only so the UI can show that a
Claude session is connected. No `claude` start flag is needed.

(Claude Code's experimental development channels are not supported: they need
`--dangerously-load-development-channels` for a plugin that is not allowlisted.)

### Plugin against a container daemon

The bridge is a small stdio process. Either it runs on the host and talks to a daemon container,
or `tn-launch` runs it inside the container.

**Bridge on the host** (the plugin's binary), daemon in the container: set `TN_DAEMON_URL` in the
environment Claude Code starts with:

```bash
export TN_DAEMON_URL=http://127.0.0.1:7070   # container published with -p 127.0.0.1:7070:7070
```

With it set, the bridge and hooks use that daemon and never autostart a local one; if it is not
healthy the bridge exits with an actionable error. Equivalent manual form:
`telemetry-nerd bridge --daemon-url http://127.0.0.1:7070`.

**Nothing on the host**: set `TN_CONTAINER` to the running container's name instead (resolution
step 3). `tn-launch` runs `telemetry-nerd bridge` and `telemetry-nerd hook ensure|pending` inside
it via `podman exec -i` (or `docker exec -i`; `CONTAINER=docker` picks it, same convention as the
justfile's `docker-build`), and downloads nothing:

```bash
export TN_CONTAINER=telemetry-nerd   # the container's --name, e.g. from `just docker-run`
```

The container must already be running. `TN_DAEMON_URL` isn't needed here — inside the
container the bridge's default (`http://127.0.0.1:7070`) already reaches the daemon over its
own loopback.
