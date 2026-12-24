What fraction of observations exceeded x? From a distribution dataset (query_distribution).

x in the metric's unit (e.g. 0.25 for 250 ms). start/end: optional time range (default the
whole dataset); it snaps outward to whole steps. Counts are merged across series by
summing (additive) unless by_series=true.
Exact when x is a source bucket edge; otherwise `fraction` is [min, max] bounded by the
bucket containing x (`inside_bucket`), never interpolated. `ci95` is the Wilson interval
for sampling noise. n is the number of observations; `low_count` means too few to trust.
Each series carries an `evidence` statistic you can pass to finding_create as is.
On query-chosen buckets (Elasticsearch, [lo, hi) edges) the answer is the fraction at
or above x: compare is ">=" (">" otherwise).

