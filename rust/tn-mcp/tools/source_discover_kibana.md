List index patterns a Kibana instance knows about, so you can connect the
underlying Elasticsearch/OpenSearch cluster directly with
source_connect(url=<the ES/OpenSearch url, not this Kibana url>,
flavor="elasticsearch", index_pattern=..., time_field=...).

Discovery only: this never queries through Kibana itself - the Query DSL queries
telemetry-nerd runs always go straight to Elasticsearch/OpenSearch (there is no
Kibana-proxied query path; see telemetry-nerd-sgb). Kibana is consulted only to
learn what index patterns exist and which time field each one is configured with.
Reads Kibana's saved-objects API (/api/saved_objects/_find?type=index-pattern),
which inlines the configured time field; Kibana's newer /api/data_views list
endpoint omits it, so saved-objects was picked instead even though it is Kibana's
older, deprecated-but-still-served API.
Each entry: id, title (the index pattern string, e.g. "logs-*", pass as
index_pattern), and time_field when Kibana has one configured (pass as time_field;
when absent you still need to supply one yourself to source_connect).
Auth: same convention as source_discover_grafana (auth_env/auth_file, NEVER the
secret itself; auth_scheme: bearer | basic | apikey).

