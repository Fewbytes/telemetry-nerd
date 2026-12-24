Connect a source at runtime (no daemon restart): Prometheus-compatible (Prometheus,
Thanos, Mimir, VictoriaMetrics) or an Elasticsearch / OpenSearch cluster.

Public demo sources connect by name alone, e.g. source_connect(name="grafana-play"):
url, flavor, resolution (series interval) and politeness come from the registry (see public_sources);
only `replace` applies then. The registry also holds the user's own entries
(~/.config/telemetry-nerd/sources.toml or $TN_SOURCES_FILE, same schema), e.g. a
workshop's or a team's sources: when the user names one, connect it by name. A registry
source behind a Grafana
proxy can be pointed at another Grafana with the same datasource uid:
source_connect(name=..., grafana="<url>/grafana") (a local copy).
Give `url` to connect anything else.
url: API base without /api/v1, e.g. http://prometheus:9090, a VictoriaMetrics
/select/0/prometheus path, or a Grafana datasource proxy
https://<grafana>/api/datasources/proxy/uid/<uid>.
grafana + uid: connect a datasource you found with source_discover_grafana (e.g.
source_connect(name="play-mimir", grafana="https://play.grafana.org",
uid="grafanacloud-prom")), without building the proxy url yourself. For a Prometheus-
compatible datasource, the datasource's own buildinfo (through Grafana's proxy)
decides `flavor` (e.g. VictoriaMetrics -> victoriametrics); the given `flavor`
argument is ignored. For an Elasticsearch/OpenSearch datasource, index_pattern and
time_field are read from the datasource's own Grafana config (jsonData.database /
jsonData.timeField) instead of being probed, and queries go through Elasticsearch's
`_msearch` endpoint, which is all some Grafana ES/OpenSearch proxies (e.g. CERN's
monit-grafana-open) pass through - a raw `_search` gets 403'd there. Grafana cannot
always tell Elasticsearch and OpenSearch apart, so this defaults to "elasticsearch"
when unsure. Mutually exclusive with url.
flavor: "victoriametrics" (MetricsQL rollup), "prometheus" (also works on VM, Thanos,
Mimir), "elasticsearch" or "opensearch" (one adapter serves both; flavor only changes how
the version is read); ignored when grafana+uid detect it.
Elasticsearch / OpenSearch: url = the cluster base URL (e.g. https://es.example:9200, or
a reverse-proxy path prefix); index_pattern (required) = the indices this source reads,
e.g. "access-logs-*" (lowercase; a comma-separated list may use *; never bare * or
_all); time_field (required, no default) = the date field documents are bucketed by,
e.g. "@timestamp". resolution: the finest query step accepted (default 1s; documents have
no series interval). Through Grafana (grafana+uid), index_pattern/time_field are
detected automatically instead (see above).
resolution: the series interval. "auto" (default): measured from the sample spacing
(median spacing per job, i.e. the scrape interval for scraped metrics; the coarsest
job's when they differ), re-measured by source_learn; or
a duration (e.g. 15s, 60s) that overrides the measurement. source_status shows both.
Secrets: NEVER pass a token. Ask the user to put it in a file (auth_file, absolute
path; picked up immediately) or an env var of the daemon (auth_env, the variable
NAME; needs a daemon restart if set later).
auth_scheme: bearer | basic ("user:pass") | apikey (an Elasticsearch API key as
Elasticsearch/Kibana hand it out, the encoded id:api_key, sent as "ApiKey <key>") |
sigv4 (Amazon OpenSearch Service only). With grafana+uid, this is Grafana's own token
(the proxy forwards it); it needs access to that datasource.
sigv4: AWS SigV4 request signing for Amazon OpenSearch Service. Takes no auth_env/
auth_file - credentials come from the daemon's standard AWS credential chain
(AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY/AWS_SESSION_TOKEN, the shared config/
credentials files, or an instance/task role) - but needs auth_region (e.g. "us-east-1").
Each request is signed individually; there is no static token to inspect.
OAuth (interactive SSO login, e.g. Okta): give oauth_authorize_url, oauth_token_url,
oauth_client_id (and oauth_client_secret_env / oauth_scopes if the IdP app needs
them) instead of auth_env/auth_file. The first source_connect call drives an
interactive login (it returns once you, the user, finish logging in at the URL
Claude shows you) and then connects; mutually exclusive with auth_env/auth_file.
oauth_flow: "authorization_code" (default, interactive SSO login) or
"client_credentials" (machine-to-machine: no browser, requires oauth_client_secret_env).
Politeness for shared/public servers: lower max_concurrency, set min_interval
(e.g. 500ms), raise timeout (e.g. 60s).
profile_source: name of another source with downsampled data of the same series (e.g. a
Thanos downsample-1h datasource, connected with resolution=1h); long-time-range operating
profiles are read from it.
timezone: IANA timezone (e.g. Europe/Berlin) the operating profile counts hour-of-day and
hour-of-week in. Set it where load follows people (business hours, DST shifts); default UTC.
The source is probed before it is saved; it persists across daemon restarts.
Returns {source, status} (plus {backend} when detected via grafana+uid).

