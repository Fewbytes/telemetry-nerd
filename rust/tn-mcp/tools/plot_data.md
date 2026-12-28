Draw data YOU supply as a line panel in the shared workspace: no source query.

For showing the user numbers you hold (a computation, a table from the conversation, a
comparison), not for investigating a source: use query + show for that. The data is
fixed, never re-fetched, and labelled as supplied by you.

question is REQUIRED: what this graph answers.
series: [{label, ts: [...], values: [...]}]; one entry per line. ts are epoch
milliseconds or ISO-8601 with timezone, strictly increasing, whole seconds; values are
finite numbers, same length as ts. Points missing from a series show as gaps.
data: instead of series, one shared table. Labelled columns {"ts": [...], "a": [...]}
(the column named ts, time or timestamp is the time axis) or a matrix [[ts, a, b], ...]
(the first column is the time axis; columns names them, default c0, c1, ...). Time is
epoch milliseconds or ISO-8601 with timezone; every other column is one line; null is a gap.
At most 5 lines per plot: for 6..8 series call once per group of at most 5 (small
multiples, same y-range); more than 8 is over_limit.
kind: "line", "heatmap", "histogram_heatmap", "histogram", "ecdf", "qq", "quantile_curve", "ccdf", "bar" or
"bar_grouped". Circular and 3-D forms are never
rendered, with no override: such a kind fails with refused_form and nothing is drawn. For parts of a
whole, call again with kind="bar".
kind="heatmap": data is a matrix [[...], ...] or labelled columns, up to 100 rows by
100 columns, no time axis; labels name the rows (default r0, r1, ...), columns the
matrix columns (default c0, c1, ...). The legend states the colour mapping.
kind="histogram_heatmap": a series of histograms over time (Prometheus buckets or an
Elasticsearch histogram aggregation). data is a matrix [[ts, b0, b1, ...], ...], time in epoch
milliseconds then one count per bucket; bounds are the buckets' upper edges in column order
(REQUIRED, null = +Inf). Time is x, your own buckets are y (never rebinned), colour is the
count per interval. cumulative=true says the counts are Prometheus classic _bucket counters
(cumulative over le and over time): they are differenced and a counter reset is a blank
cell, not a negative count; the first snapshot only anchors the first interval.
kind="histogram"|"ecdf"|"qq"|"quantile_curve"|"ccdf": data is an array [...], labelled columns or a matrix,
no time axis, at most 4 columns (more is over_limit). qq takes exactly 2 columns (else
kind_shape_mismatch), of any lengths, plots their quantiles against each other and states
each n; null values are dropped and counted.
kind="bar": data is an array or one labelled column; labels (REQUIRED, one per bar, at most
50 bars) name the bars. Sorted descending, zero baseline; null is drawn as "no value".
kind="bar_grouped": data is 2 to 4 labelled columns sharing labels; one bar series each.
Both bar kinds draw a value axis with ticks and the unit, and a value on each bar up to 12
categories (grouped: whatever the number of series).
scale (bar kinds only): "linear" (default) for amounts, from a zero baseline. "ratio" when
the values ARE ratios (a / b, now / baseline, 2024 count / 2021 count: 1 means no change):
you declare it, nothing guesses it. Ratios are drawn on a log axis centred on 1 with
symmetric ends (x0.5 ... x2), bars growing up or down from a marked no-change line at 1,
values labelled as x-multiples; every value must be > 0 (else not_positive). Never draw
ratios or % change as linear bars from zero: the eye then reads 0.5 and 2 as unequal changes.
For % change, pass the ratio (1 + pct/100) with scale="ratio". Linear bars that look like
ratios (unit "a / b", ratio, x, vs, index; question naming a ratio or a change; no unit and
every value in (0, 10) on both sides of 1) are drawn but warn ratio_on_zero_baseline,
also a caveat on the panel: draw again with scale="ratio" if they are ratios.
intervals (bar kinds only): {column: [[lo, hi] | null, ...]}, one entry per row (the column
of an array is "values"), drawn as a whisker on each bar, e.g. a confidence interval;
lo <= value <= hi (else bad_interval), null where there is none or the value is null.
unit: optional y-axis unit, recorded as "provided by claude".
metric_type, bounds_lo, bounds_hi: optional type of what the numbers measure (counter,
gauge, histogram, summary...) and natural bounds, recorded as "asserted by claude" like
unit. Line panels only (kind="line", series or data): any other kind refuses them.
Without metric_type the line's type is undetermined and it is drawn under the cautious
model: never merged across time (it may be a percentile), so every point stays at its own
step; a note says so, and when every series only rises another says "type unknown, may
need rate()". Without unit the axis reads "unit unknown"; without bounds no natural range
is drawn. Pass what you know.
set: a metric set instead of series/data: [{name, role?, series | data, unit?}], 1 to 6
members that you read together (e.g. request rate, error rate, p99 of one service), with
the one question for the set. Each member's series or data takes the forms above and is
drawn as its own panel with its own y scale and unit, all on one shared time axis, window
and crosshair, in one workspace entry. Members are never resampled onto each other: each
states its n, missing, step and coverage. A set draws; it does not say the members are
related, that claim is yours. More than 6 members is over_limit: split into two sets.
Returns {group, url, roles, notes} instead of {panel, url, warnings}.
compute: opt in to a compute-server feature by name. No compute server exists yet, so
any value fails with compute_unavailable; leave it out to draw the plain chart.
target="charts": draw on the Charts page instead of this session's workspace (see show);
the right place for "show me a graph of X" that is not an investigation.
table: instead of data, draw columns of a table dataset (table_import, tn.put_table):
{"dataset": "d_…", "columns": ["share"], "labels": "road_type"}. Every kind but line and
histogram_heatmap; labels names the column whose values name the bars (bar kinds), and
intervals come from the table's declared intervals. The panel illustrates the table, it
is not evidence: cite the table's cells as statistics. The limits above apply (filter or
aggregate in run_code first).
Returns {panel, url, warnings}; a line panel adds series: ["label: n=.., missing=.."], where
missing counts the steps of the panel's grid (the coarsest step holding every stamp you
gave) where that line has no value from you (a null, or a stamp only other lines have).
Those steps, and only those, are marked "no value supplied" on the panel's coverage rug:
your data has no source, so nothing else about its coverage is inferred.

