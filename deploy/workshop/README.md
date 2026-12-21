# Workshop lab stack

Nerd Shop data for the DevOpsDays workshop (spec:
`docs/superpowers/specs/2026-11-16-devopsdays-workshop-lab-design.md`).

```bash
just workshop-up            # local fallback: VM + Grafana + generator, http://127.0.0.1:8088/grafana
just workshop-up hosted     # hosted: + Elasticsearch, Kibana, access logs
just workshop-down          # stop (volumes kept); CONTAINER=docker for `docker compose`
```

`make_env.sh` writes `.env` with random secrets on first run (`PUBLIC_URL`, `EDGE_PORT` and
`WORKSHOP_ANCHOR` from the environment). Kibana saved objects: `es-setup/kibana-import.sh` (see
its header). Telemetry Nerd connects with `source_connect(name="devopsdays")` (hosted) or
`source_connect(name="devopsdays", grafana="http://127.0.0.1:8088/grafana")` (local).

| Service | Where | Notes |
|---|---|---|
| nginx edge | 127.0.0.1:8088 (`EDGE_PORT`) | `/grafana` (anonymous Viewer; datasources `nerdshop-vm`, `nerdshop-es`), `/kibana` (hosted), read-only `/vm`, `/es` |
| VictoriaMetrics, Elasticsearch | compose network only | never published |
| gen | compose network | live `/metrics`, scraped every 15 s |
| backfill | one-shot | the world's history (14 days before the anchor, up to now) into VM |
| logs | hosted profile | access logs into ES: the last 3 days on start, then every minute |

Same `WORKSHOP_SEED` and `WORKSHOP_ANCHOR` give the same world; `truth.json` comes from
`podman-compose run --rm gen truth --out /dev/stdout`.

Before exposing Kibana publicly, it needs a read-only anonymous role (ES security is off here).
