# Workshop lab stack

Nerd Shop data for the DevOpsDays workshop (spec:
`docs/superpowers/specs/2026-11-16-devopsdays-workshop-lab-design.md`).

```bash
cp .env.example .env                              # set GRAFANA_ADMIN_PASSWORD
podman-compose --profile hosted up -d             # hosted: + Elasticsearch, Kibana, log backfill
podman-compose --profile local up -d              # local fallback: VM + Grafana + generator
```

| Service | Where | Notes |
|---|---|---|
| Grafana | 127.0.0.1:3300 | anonymous Viewer; datasources `nerdshop-vm`, `nerdshop-es` |
| Kibana | 127.0.0.1:5601 | hosted profile only |
| VictoriaMetrics, Elasticsearch | compose network only | never published |
| gen | compose network | live `/metrics`, scraped every 15 s |
| backfill | one-shot | the world's history (14 days before the anchor, up to now) into VM |
| logs | hosted profile | access logs into ES: the last 3 days on start, then every minute |

Same `WORKSHOP_SEED` and `WORKSHOP_ANCHOR` give the same world; `truth.json` comes from
`podman-compose run --rm gen truth --out /dev/stdout`.

Before exposing Kibana publicly, it needs a read-only anonymous role (ES security is off here).
