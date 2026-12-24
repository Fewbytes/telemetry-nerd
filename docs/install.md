# Installing Telemetry Nerd

Two supported paths: `uv tool install` (local) or the container image.

## uv

Requires [uv](https://docs.astral.sh/uv/) and, for source installs, node/npm (the wheel
build compiles the Svelte UI and bundles it as `telemetry_nerd/ui_dist`; see
`hatch_build.py`).

```bash
uv tool install -c https://raw.githubusercontent.com/Fewbytes/telemetry-nerd/master/constraints.txt \
  git+https://github.com/Fewbytes/telemetry-nerd   # or a local path / built wheel
telemetry-nerd serve        # UI + API + MCP at http://127.0.0.1:7070
```

`uv tool install` does not read the project's `uv.lock`: without `-c` it takes the newest
version each dependency's bounds allow, which may be one the tests never ran on. `-c
constraints.txt` pins every dependency to the lock. For a released version, take both from the
same tag (`.../v0.2.0/constraints.txt` and `git+https://...@v0.2.0`); from a source checkout,
`-c constraints.txt .`. The container image installs the same pins.
`constraints.txt` is `uv export` of `uv.lock` (the command is in its header); after changing
dependencies, re-run that command (a unit test fails while the two differ).

### Optional `analysis` extra

Tier-2 code (`run_code`, an IPython kernel subprocess) always has numpy, polars and duckdb. The
`analysis` extra adds pyarrow, scipy, statsmodels, scikit-learn, ruptures and pywavelets (about
320 MB installed, plus pandas as a statsmodels dependency); the daemon itself never needs pyarrow:

```bash
uv tool install -c <constraints.txt URL as above> 'telemetry-nerd[analysis] @ git+https://github.com/Fewbytes/telemetry-nerd'
```

Skip it if you only use the built-in analysis tools; add it for statistical tests, regression,
clustering, change-point detection (ruptures) or wavelets in kernel code. ruptures has no
Python 3.14 wheel yet, so installing the extra on 3.14 compiles it (needs a C compiler).

Data lives in `$TN_DATA_DIR` (default `~/.local/share/telemetry-nerd`). Point it at a
metrics source with `TN_SOURCE_URL` (default `http://127.0.0.1:8428`) and `TN_SOURCE_FLAVOR`
(`victoriametrics` | `prometheus` | `elasticsearch` | `opensearch`; the last two need
`index_pattern` and `time_field` too, so they're normally set up with the `source_connect` tool
at runtime rather than these env vars — see below).

### Elasticsearch / OpenSearch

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

Building a wheel without node: `TN_SKIP_UI_BUILD=1 uv build --wheel` gives an API-only wheel
(the daemon warns that the UI is missing). `just verify-install` builds a wheel, checks it
contains the UI and no dev-only deps, installs it into throwaway dirs and smoke-tests `serve`.

## Your own named sources

`source_connect(name=...)` knows the public demo sources built in. Add your own (a team's, a
workshop's) in `~/.config/telemetry-nerd/sources.toml` (or the file `TN_SOURCES_FILE` names), in
the same format as `src/telemetry_nerd/sources/public-sources.toml`; an entry with a built-in's
name replaces it. The file is read when the daemon starts, and a file that does not validate stops
the daemon with its path in the error.

## Compute

The models (analyze, spectrum, fleet, compare_seasonal, check_littles_law, binding_verdict,
operating_profile and the analysis panels) run in separate compute worker processes, not in the
daemon: `telemetry-nerd-compute`, installed with the package. The daemon starts them on demand
(one is prewarmed after a session's first query), keeps them warm, and hands each request its
datasets as Arrow IPC files under `$TN_DATA_DIR/compute/` (exported once per dataset; the worker
never opens the daemon's databases). A worker's stderr goes to `$TN_DATA_DIR/compute.log`.

When compute cannot answer, the tool returns `compute_unavailable` with a `reason`
(`not_installed`, `version_mismatch`, `disabled`, `crashed`, `crash_loop`, `timeout`), what to
ask the user, and the tools that work without compute (query, show with plain marks, plot_data,
query_distribution, fraction_over, the catalog, workspace and evidence tools). Nothing is
downloaded: installing Python and the compute package is the user's decision.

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

`telemetry-nerd-compute --version --json` prints what an install is (version, protocol, schema
hash, Python) without importing numpy. `/api/health` reports the compute state.

## Container (podman or docker)

### Run the published image

Images are built by CI for `linux/amd64` and `linux/arm64` and pushed to GHCR **only for version
tags** (`v*`; the tag must match the version in `pyproject.toml`). Regular commits never publish
one, so a version that was just tagged may take a few minutes to appear. Tags
(`ghcr.io/fewbytes/telemetry-nerd`):

| Variant | Tags | Contents |
| --- | --- | --- |
| slim | `X.Y.Z`, `X.Y`, `latest` | daemon + IPython kernel deps (~560 MB) |
| full | `X.Y.Z-full`, `X.Y-full`, `latest-full` | slim + the `analysis` extra (~800 MB) |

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

Claude's analysis code (the tier-2 `run_code` tools) runs as IPython kernel subprocesses inside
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

- Runs as non-root user `tn` (uid 10001).
- `EXPOSE 7070`; `HEALTHCHECK` polls `/api/health`. With podman the image must be built with
  `--format docker` (the recipe does this) or the healthcheck is dropped.
- The build strips debug symbols from native extensions; the slim image has no pyarrow (the
  daemon does not use it), the `-full` one has it without its development files and Flight. Local
  state (`.tn-data`, `*.duckdb`, `*.db`) is excluded by
  `.dockerignore`.
- Env: `TN_SOURCE_URL`, `TN_SOURCE_FLAVOR`, `TN_PORT`, `TN_DATA_DIR`, `TN_HOST`
  (image default `0.0.0.0`), `TN_ALLOWED_HOSTS` (comma-separated extra Host/Origin names).

### Network security

The daemon has no authentication. Outside the container it binds `127.0.0.1`. Inside the
image `TN_HOST=0.0.0.0` is required (a loopback bind is unreachable through a published
port), but the Host/Origin allowlist (DNS-rebinding and cross-site WebSocket protection) is
**unchanged**: only `127.0.0.1`, `localhost` and `[::1]` are accepted. So publish the port on
loopback (`-p 127.0.0.1:7070:7070`) and browse `http://127.0.0.1:7070`. To reach it by another
name set `TN_ALLOWED_HOSTS=name`, and only then put it behind something that authenticates.

## Claude Code plugin

The plugin (`.claude-plugin/`, `.mcp.json`, `hooks/hooks.json`) starts everything through one
launcher, `scripts/tn-launch`, which picks the first install it finds:

1. `TN_USE_SOURCE=1` and a source checkout at the plugin root: `uv run --directory <root>`.
2. `telemetry-nerd` on `PATH` (`uv tool install ...`).
3. A source checkout at the plugin root (needs `uv`): `uv run --directory <root>`.
4. `TN_CONTAINER=<name>` set and `podman` or `docker` on `PATH`: execs into that container
   (`podman exec -i <name> telemetry-nerd ...`) instead of running anything on the host.
5. Otherwise it fails loudly (exit 127, stderr: how to install). The `ensure` hook reports the
   same message as session context and never blocks the session.

Opt-in, experimental: `TN_SHELL=rust` runs `bridge` and the two hooks from the Rust `tn-shell`
binary instead (from `TN_SHELL_BIN`, a local build or a pinned release download; same output and
daemon autostart, ~20 ms instead of seconds of Python start-up per prompt); the daemon itself is
still the Python install above. Any problem with the binary falls back to the list above. See
`rust/tn-shell/README.md`.

So for a marketplace install, `uv tool install` first, then `/plugin marketplace add
Fewbytes/telemetry-nerd` and `/plugin install telemetry-nerd@telemetry-nerd`.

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

### Channel vs. hook delivery

Workspace UI events reach Claude Code one of two ways (`core/presence.py`):

- **channel** (push): live over the bridge's `/ws/bridge` socket, the moment an event happens.
  Requires the connecting MCP client to advertise the experimental `claude/channel` capability
  during initialize, or `TN_CHANNEL=1` in the bridge's environment.
- **hook** (poll): the default today, since Claude Code doesn't advertise `claude/channel` yet.
  The `UserPromptSubmit` hook (`tn-launch pending`) claims and prints whatever queued since your
  last prompt. No live push, but no unread backlog either — it drains on every turn.

**If/when Anthropic ships `claude/channel` support in Claude Code, no action is needed here.**
The bridge already detects it automatically: `client_advertised_channel()` in
`bridge/proxy.py` checks `ClientCapabilities.experimental` on every session and calls
`gate.enable()` the moment it sees the capability, switching that session from `hook` to
`channel` mode on the spot. `TN_CHANNEL=1` exists only to force the same switch early, e.g. for
testing against a client build that supports it but doesn't advertise it yet.

### Plugin against a container daemon

The bridge is a small stdio process. Either it runs on the host and just talks to a daemon
container, or (no CLI on the host at all) `tn-launch` execs it inside the container directly.

**CLI on the host** (install 2 above), daemon in the container: set `TN_DAEMON_URL` in the
environment Claude Code starts with:

```bash
export TN_DAEMON_URL=http://127.0.0.1:7070   # container published with -p 127.0.0.1:7070:7070
```

With it set, the bridge and hooks use that daemon and never autostart a local one; if it is not
healthy the bridge exits with an actionable error. Equivalent manual form:
`telemetry-nerd bridge --daemon-url http://127.0.0.1:7070`.

**No CLI on the host**: set `TN_CONTAINER` to the running container's name instead (resolution
step 4 above). `tn-launch` execs `telemetry-nerd bridge`/`ensure`/`pending` inside it via
`podman exec -i` (or `docker exec -i`; `CONTAINER=docker` picks it, same convention as the
justfile's `docker-build`):

```bash
export TN_CONTAINER=telemetry-nerd   # the container's --name, e.g. from `just docker-run`
```

The container must already be running. `TN_DAEMON_URL` isn't needed here — inside the
container the bridge's default (`http://127.0.0.1:7070`) already reaches the daemon over its
own loopback.
