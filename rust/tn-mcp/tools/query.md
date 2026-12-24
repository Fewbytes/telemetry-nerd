Fetch a query as a dataset of min/max/avg/count buckets: PromQL/MetricsQL, or an
Elasticsearch/OpenSearch request body.

question: optional, the question this data should answer; echoed back with the
`show(dataset, question)` call that draws it (a panel needs its question).

source: a name from source_list (default "default").
start/end: `now`, `now-<dur>` (e.g. now-6h), epoch ms, or ISO-8601 with timezone.
Omitted: start is the workspace's default range (the user sets it; now-1h unless set),
end is now.
step: `auto` (~600 buckets) or a duration like 30s, 1m, 5m.
Name-template families (catalog entries like airflow_ti_finish_*_removed): write the template
where a metric name goes to select every member; the text in the slot becomes the `dimension`
label, so `sum by (dimension) (airflow_ti_finish_*_removed)` and fleet(by=["dimension"]) work.
Range functions over a family (rate(...[5m])) need a victoriametrics source (keep_metric_names).
Quantiles: write histogram_quantile(q, sum by (...) (rate(x[$__rate_interval])))
as the WHOLE expression. It is evaluated per step (never rolled up) and each bucket
carries n, the observations behind it; buckets with n < 10/(1-q) are flagged
low_count. Wrapping a quantile in sum/avg/max/*_over_time is refused.
The catalog also flags plain metrics it knows are pre-computed, non-mergeable
statistics (a summary's own `quantile=` series, an exported `..._p99` gauge, median,
MAD, IQR, truncated mean — see the mergeability table): aggregating those with
avg/sum/min/max/*_over_time or a multi-series merge is refused the same way.
`allow_nonmergeable=true` charts it anyway: the summary gets the caveat
`nonmergeable_aggregation` and `summary.nonmergeable` {uses, explanation} (averaging
pre-computed p90s across 24 hours overstated it by 68.5% in the canonical example —
recompute from the merged histogram/raw data instead). Such a dataset still cannot go
through fleet, compare_seasonal, analyze, spectrum or filter: those refuse a percentile.
On a source whose jobs have different series intervals, a query is read at the coarsest
series interval of the metrics it names (summary.series_interval says which and why;
the source's coarsest job's when a metric's is unknown).
$__rate_interval expands to 4 x series interval (the series interval is the scrape
interval for scraped metrics), so the min/max of a bucket are of near-instant rates and
a spike is not averaged away over the step; in a quantile it expands to max(4 x series
interval, step + series interval). Prefer it over a fixed [1m]/[5m] as the query window
of every rate (a query window spanning many steps cuts the effective n).

Elasticsearch / OpenSearch sources: expr is the native request body (JSON), shown
verbatim, with no time range in it (time is start/end/step; the adapter adds the
date_histogram). Forms: {"query": {...}} alone = documents per second, e.g.
{"query": {"query_string": {"query": "service.name:checkout AND NOT url.path:"/healthz""}}};
"aggs" with ONE of value_count (a field's values per second), stats (mean/min/max and
count per query bucket: latency, e.g. {"aggs": {"lat": {"stats": {"field":
"event.duration"}}}}), percentiles with exactly one "percents" value (a quantile,
TDigest-approximate, never rolled up); optionally inside ONE terms aggregation (one
series per term; documents without the field are in no series unless terms sets
`missing`; a too-small size is refused, never truncated). Query buckets are
[t - step, t): a document on a boundary lands one bucket later than a Prometheus
sample. An empty interior bucket reads as 0/s (caveat zero_is_no_documents). Rate forms
carry no unit: pass unit (e.g. req/s) to show when you know it.
Concurrency from access logs (not an ES aggregation; no terms grouping): {"query": ...,
"aggs": {"l": {"in_flight": {"field": "event.duration", "unit": "ns", "timestamp":
"end", "max_duration": "5m"}}}} = the number of requests in flight, exact time average
(min/max) per query bucket, each document spanning its duration. unit (s|ms|us|ns) and
timestamp (start: the time field marks the request's start; end: its completion, most
access logs) are required, never guessed. It reads every document of the range plus
max_duration: more than 100000 is refused (shorter range, narrower query), never
sampled; requests longer than max_duration seen mark an undercount span; the
assumptions (every request logged once, the newest buckets undercount) come back as
source_warning caveats.

Returns {dataset, summary}. The summary is compact; raw series stay on the server.

