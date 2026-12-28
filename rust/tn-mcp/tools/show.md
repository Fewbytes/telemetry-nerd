Draw a dataset as a panel (mean line + min/max envelope) in the shared workspace.

target="charts": the user only wants to see something ("graph p99 of checkout"), not
investigate it. The panel goes to the Charts page (panels only; created on first use)
and this session's workspace stays as it is. Omit it to draw in this session's workspace.

question is REQUIRED: the explicit question this graph answers, e.g.
"Did checkout latency rise after the 14:00 deploy?".
unit: optional y-axis unit (e.g. "s", "B", "ms", "items", "req/s"). Pass it
when you know the unit from context the metric name doesn't reveal — you read
the emitting code, or you know the generating tool's conventions. Your unit
overrides suffix inference and is persisted with provenance ("provided by
claude"), so only pass a unit you can actually vouch for. It is CHECKED: a unit that
contradicts what the catalog or a derivation rule says the expression returns is
refused (a label never rescales data). Named failure mode — ratio vs percent: a
fraction of a whole (1 - rate(idle), errors/total, s/s) is unit "ratio" in [0,1];
"%" means 0-100 and needs 100 * (...) in the expression. Same for s vs ms and bytes
vs bits. If the catalog is wrong, fix it with catalog_write (basis) instead.
bounds_lo / bounds_hi: optional natural bounds of what the expression measures, for a
derived expression the catalog cannot bound (a ratio of your own making, an
error rate, a utilisation). Like unit, they are recorded as "asserted by claude" and
shown in the badge, so only assert what physically holds (e.g. 0 and 1 for a fraction
of a whole). They OVERRIDE the catalog's and any derived bounds for this panel. Not
stored (a warning says so) on heatmap, histogram, spc, spectrum or filter panels. Closed bounds become the default y axis (zoom stays available, badged).
metric_type: optional type of what the expression measures (counter, gauge, histogram,
summary...), recorded as "asserted by claude" like unit. Pass it when the catalog does
not know the type: a line whose type nothing determines is drawn under the cautious
model (never merged across time, labelled "type undetermined").
Known derivations (1 - rate(idle), errors/total, used/limit, 100 * ratio) are bounded
automatically; pass these only when no rule applies or the rule is wrong.
mark: auto (heatmap for distributions, lines otherwise). For distributions also:
percentiles (per step, the SOURCE bucket holding each of `quantiles`, 1-4 of 0.5, 0.9,
0.95, 0.99, 0.999, drawn only where n >= 10/(1-q); never interpolated), histogram,
ecdf, quantile_curve (inverse ECDF as bucket boxes), ccdf (P(X > x), log-log, exact at
bucket edges), qq (quantiles of windows[0] against windows[1], y=x = same distribution;
needs exactly 2 windows, e.g. before vs after a deploy). The last five need windows and
are the OPENING view of one distribution panel whose toggles switch between them: draw one
panel per question and tell the user which toggle answers an adjacent one (CCDF: the
tail). show with another of these marks on a dataset and time ranges an open panel
already draws switches that panel's view instead (answer reused: true, same panel id) and
records the question as that view's title.
spc (time series): control chart from analyze: series, centre line, 3-sigma band,
violations, shaded baseline; windows=[{start, end}] is the baseline (default first half).
seasonal (time series, after compare_seasonal): now vs previous cycles (faint), their
median and 90% band, flagged points; the user can switch to the ratio view.
fleet (many series of one metric, after fleet or directly): spread band across members
(min-max, 10-90, 25-75 shaded), median, outlying members drawn and labelled, n per step.
littles (the concurrency dataset of check_littles_law): per group, L and λ·W per window
with 95% bands and a ratio strip (1 = consistent) coloured by verdict.
spectrum / spectrogram (time series): periodicity panels; spectrogram needs `segment`
(e.g. "30m", state it in your answer) and takes `overlap` (default 0.5). view: for a panel
drawn from filter(): the default view (overlay | filtered | removed | raw).
windows (histogram/ecdf/qq): 1-4 [{start, end, label}] compared on one chart, e.g. the
spike vs the preceding baseline; each time range sums whole query steps, n is shown per
time range.
More series than a line chart draws (5) are never dropped: members of one group (pods,
instances... of one metric) are drawn as a fleet (mark auto); other series as the 4 that
stand out most plus one grey "others" band (their median and min-max). `warnings` says
which, and names every summarised series. Percentiles over the budget are refused.
A plain selector of a counter (a running total) is drawn as its rate, from a new dataset
over the same time range; the answer says so under `auto`. raw=true draws exactly the dataset.
Code outputs (expr code:<node>/<name>) are fixed data: drawn as produced, unit as the code
declared it, a declared interval as the band; ops that re-fetch (compare_seasonal,
reference time ranges, marginals, profiles) refuse them. A fit (estimate) is not drawn: show
its _prediction dataset or cite its parameters as statistics.
compute: opt the panel in to compute features (model output, off by default). Only
["normal"] here: the seasonal normal band from the operating profile (computed on first
use), whose range then joins the default y range. Without it the panel is the plain
chart: series, envelope, n and missing, limit line. Other compute features are their own
call, and making it is the opt-in: show_marginal, filter, an analysis mark (spc, fleet,
seasonal, littles, spectrum, spectrogram). With no compute server attached any opt-in
fails with compute_unavailable; drop it to draw the plain chart.
Returns {panel, url, warnings, reused?, auto?, y_range_notes?} (url: the panel on the Charts page
for target="charts"): the y range defaults to the reference
range (data, normal range when opted in, physical limit); y_range_notes says what was
not available.

