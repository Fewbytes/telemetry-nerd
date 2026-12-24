List datasources exposed by a Grafana instance, e.g. https://play.grafana.org or
https://grafana.wikimedia.org, so you can connect one by uid with
source_connect(name=..., grafana=url, uid=...).

Without auth_env/auth_file: /api/frontend/settings, what an anonymous visitor's own
browser loads (what it contains depends on the instance's anonymous-access setting).
With a Grafana API token or service account token (auth_env/auth_file, NEVER pass
the token itself; auth_scheme: bearer | basic): /api/datasources, the authoritative
list, including datasources hidden from anonymous users.
Each datasource: uid (pass to source_connect), name, type (Grafana's plugin id),
is_default, backend_hint (Grafana's own unverified jsonData.prometheusType, e.g.
Mimir/Thanos/Cortex, when an admin set it), and supported. supported=false
datasources (Loki, InfluxDB, Elasticsearch, ...) are listed but cannot be connected
(see telemetry-nerd-sgb). The actual backend/flavor
(Prometheus/Thanos/Mimir/VictoriaMetrics) is only established once connected:
source_connect(grafana=..., uid=...) asks the datasource's own buildinfo.

