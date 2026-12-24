Is measured mean concurrency L consistent with throughput x mean latency (L = λ·W)?

Signals: `binding` = the key of a littles_law binding (catalog_bind / catalog_relations;
its join_on is the default `by`), or the roles directly (they override the binding):
arrival_rate = a request counter (or a histogram's _count); latency = the histogram or
summary base name with _sum/_count (W = rate(_sum)/rate(_count), a MEAN; a percentile-only
latency is refused with a hint); concurrency = the in-flight gauge. Metric names or
selectors `name{job="api"}`; the check writes the rates and `sum by (by)`.
matchers: label matchers ANDed into every role's selector (PromQL sources), e.g.
`service="checkout"`: scopes the check to one service; they appear in the datasets'
expressions, so a finding's claim scope reads them.
concurrency_source: the source the concurrency gauge is read from (default `source`).
Elasticsearch / OpenSearch access logs give arrivals and latency; concurrency is an
aggregate, so it is read as its own query from any source: source=<the ES source>, arrival_rate = a query with no aggs (documents per second, e.g.
{"query": {"query_string": {"query": "service.name:checkout"}}}), latency = the same
query with a stats aggregation on the duration field ({"query": ..., "aggs": {"lat":
{"stats": {"field": "event.duration"}}}}; W = its mean), concurrency = the in-flight
gauge name and concurrency_source = the Prometheus source it lives in, or a stats query
on an in-flight field of an ES source (its mean per step is L, so the field must hold
the TOTAL in flight, not one instance's share), or the in_flight form (L derived from
access-log documents' durations; see query) from a source independent of the arrival and
latency signals: from the signals' own ES source it is refused as circular (L, λ and W
of one set of requests agree by construction). by across two sources: an entry is a
name both share or `<signals name>=<concurrency label>`, e.g. by=["host.name=instance"]
groups the ES queries by the field host.name (the check adds the terms aggregation; do
not write one) and the gauge by the label instance; groups join on equal values (stated
as an assumption; values spelled differently show as `unmatched`). by is refused when
the concurrency is an ES query; binding is refused on an ES source; latency_unit comes
from the field's catalog unit (mapping meta.unit) when known.
window: judged span (default ~range/12); warmup: excluded from the start (e.g. "10m");
sub-steps and tiles are whole series intervals: on a source whose jobs differ, the
coarsest of the four signals' metrics' (series_interval says which and why).
latency_unit: s|ms|us|ns when the catalog does not know it (else ASSUMED s, flagged);
arrivals: auto|arrivals|completions — what the counter counts (stated in assumptions).
Result leads with `summary` (text: special-cause windows when any — the verdict answers
only whether L = λW holds overall, so `consistent` + promoted windows is not "nothing
happened" — then discrepancy, verdict, warnings), `discrepancy` (L − λW
and L/(λW) − 1, whole range and per window, with the MEASUREMENT interval: gauge sampling
floored by a Poisson-occupancy process, steady-state edge straddle, counter scrape timing,
rate lookback bound when counters are read with rate() (on VictoriaMetrics they are read as
increase() tiles ending at the gauge's scrapes: no lookback) — the counts' Poisson noise is not
in it; windows are anchored at `start`), `verdict`,
`classification` and `warnings`. Sources: measurement system (the interval; a systematic
offset over most windows), common cause (`common_cause`: at N requests/window L and λW
fluctuate ±X%; the windows' own spread; a load-peak window inside it is "not a signal by
itself"), special cause (transient windows beyond both, with `phase` peak|drain|other and
load context; and load-peak windows in `classification.promoted`, promoted on evidence
of leaving steady state — backlog growth, W rising across consecutive windows, growth
across repeated peaks; own 5% FWER — with `reason` and numbers). Verdict: consistent | L_high / L_low (a
systematic offset: time outside the latency timer, stuck/leaked requests, latency on a
subset / concurrency missing instances, gauge missing bursts, latency on a superset) |
inconsistent_in_windows (transients only); ≤5% false alarms overall. No concurrency
signal: the check says it cannot be done. `variation` lists the labelled findings.
`total` is the
ungrouped view; `groups` per `by` value; `unmatched` = groups missing from a signal
(localises a missing instance). `assumptions` (steady state, arrivals vs completions,
label sets, units, alignment, warm-up, gauge sampling) each ok/assumed/flagged. Each
group's `evidence` statistics go to finding_create as is. Draw: show(<datasets.concurrency>,
question, mark="littles").
Compact by default: the total and every flagged group (not consistent, flagged/transient
windows, promoted peaks) in full minus consistent windows' rows; other groups one row
each in `groups` (`group_columns`; at most 10, flagged first, the rest counted in
`other_groups`). detail=true: everything (large with many groups); group="pod=x": that
group in full (`group`).
