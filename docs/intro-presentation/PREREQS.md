# DevOpsDays TLV 2026 — Telemetry Nerd hands-on: before you arrive

90-minute hands-on session. Please set up **before** the session; venue Wi-Fi is shared by
everyone and installs are slow there. About 15 minutes.

## You need

- A laptop (macOS, Linux, or Windows with WSL2)
- [Claude Code](https://claude.com/claude-code), logged in with an account that can use it
- **Either** [uv](https://docs.astral.sh/uv/) **or** Docker / Podman
- Outbound HTTPS to the workshop Grafana (URL announced before the session)
- Optional, as a fallback for bad Wi-Fi: Docker/Podman to run the lab data locally
  (`just workshop-up` from a clone of the repo, ~400 MiB RAM; then ask Claude to
  "connect to devopsdays at http://127.0.0.1:8088/grafana")

## Install

### Option A — uv

```bash
uv tool install -c https://raw.githubusercontent.com/Fewbytes/telemetry-nerd/v0.2.0/constraints.txt \
  https://github.com/Fewbytes/telemetry-nerd/releases/download/v0.2.0/telemetry_nerd-0.2.0-py3-none-any.whl
telemetry-nerd --help
```

### Option B — container

```bash
docker run -d --name telemetry-nerd \
  -p 127.0.0.1:7070:7070 -v tn-data:/data \
  ghcr.io/fewbytes/telemetry-nerd:0.2.0
```

Then start Claude Code with `TN_DAEMON_URL=http://127.0.0.1:7070` so it talks to the container.

### Workshop sources (both options)

The lab's data sources are named `devopsdays` (metrics) and `devopsdays-logs` (access logs). Save
their definitions where Telemetry Nerd looks for your own sources:

```bash
mkdir -p ~/.config/telemetry-nerd
curl -fsSL https://tn-workshop.fewbytes.com/sources.toml -o ~/.config/telemetry-nerd/sources.toml
```

With the container (option B), add `-e TN_SOURCES_FILE=/sources.toml -v
~/.config/telemetry-nerd/sources.toml:/sources.toml:ro` to the `docker run` above.

### Then, in Claude Code (both options)

```
/plugin marketplace add Fewbytes/telemetry-nerd
```

then, as a separate paste (Claude Code rejects both at once):

```
/plugin install telemetry-nerd@telemetry-nerd
```

Quit Claude Code and start it again with the Telemetry Nerd channel, so what you click in the
workspace reaches Claude live (without it, those events arrive with your next prompt):

```bash
claude --dangerously-load-development-channels server:telemetry-nerd
```

## Check it works

Ask Claude:

> Connect to grafana-play and tell me how many metrics it has.

(The workshop source, `devopsdays`, goes live the day before; grafana-play is only the smoke test.)

Then open <http://127.0.0.1:7070>. If you see the workspace and Claude answered, you're ready.

## Stuck?

Come 10 minutes early; helpers will be at the front of the room. Or open an issue on
<https://github.com/Fewbytes/telemetry-nerd/issues>.
