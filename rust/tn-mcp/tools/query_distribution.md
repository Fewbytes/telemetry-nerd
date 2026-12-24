Fetch a histogram as a distribution dataset: counts per value bucket per step.

selector: the histogram metric with label filters, no functions:
  classic   http_server_request_duration_seconds_bucket{job="api"}   (le buckets)
  VictoriaMetrics  x_bucket{...}                                      (vmrange buckets)
  native    traces_spanmetrics_latency{service="checkout"}           (no _bucket suffix)
by: labels kept as separate series (e.g. ["cloud_region"]); all others are summed.
Counts are increase() over a query window equal to the query step (tiles; never from
quantiles), so they add up over time and across adjacent buckets. step: auto (~300
columns), never shorter than two series intervals (the selector's own on a source whose
jobs differ: summary.series_interval).

Elasticsearch / OpenSearch: the request body with ONE histogram aggregation, e.g.
{"query": {...}, "aggs": {"lat": {"histogram": {"field": "event.duration",
"interval": 25}}}}; group with by (one field: terms, 2+ fields: composite), not in
the selector's aggs. Its buckets are
chosen by the query (interval, offset), edges [lo, hi): re-query with a smaller
interval for more detail. Counts are doc_count per query bucket (exact).

Returns {dataset, summary}: n per series, columns with/without data, low-n columns,
the bucket scheme (the resolution limit) and the BUCKET holding p50/p90/p99 where n
is large enough. Draw it with `show` (heatmap), or `show(mark="histogram",
windows=[...])` to compare time ranges.

