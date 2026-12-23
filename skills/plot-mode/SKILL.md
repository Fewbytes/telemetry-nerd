---
name: plot-mode
description: This skill should be used when the user wants numbers drawn that Claude holds itself rather than a metric from a source: "plot these numbers", "chart this table", "draw this CSV", "compare these two samples", "q-q plot", "bar chart of these counts", "show the shares", "pie chart", "donut". Says when to use plot_data and plot_csv instead of query + show, which kind answers which question, why pie charts are refused, and the size limits.
---

# Plot mode: drawing data you supply

Plot mode draws numbers the caller passes in: a computation, a table from the conversation, a
CSV. Nothing is queried and nothing is re-fetched; the panel is labelled as supplied by Claude and
`unit` is recorded as "provided by claude". `question` is required on every call.

## Which entry

| You have | Use |
|---|---|
| A metric in a connected source | `query` then `show` (charting skill), never plot mode |
| Numbers you hold: series with timestamps, arrays, labelled columns, a matrix | `plot_data` |
| The same numbers as CSV text | `plot_csv` |
| A file or a large table to analyse and cite | `table_import`, then `run_code` (`tier2-code`); draw its columns with `plot_data(table=...)` |

A plot-mode request is ad hoc by nature ("show me a graph of these numbers"): pass
`target="charts"` so the panel lands on the Charts page and the user's active investigation stays
as it is. The reply's `url` points at it. If the user then wants to dig into it, call
`workspace_promote(panel)`: the new investigation carries the panel as an illustration only,
never as evidence.

Plot mode never replaces an investigation: data typed in by Claude is not evidence about the
source. If the numbers came from `query`, show the dataset itself.

An imported table (`table_import`) is stored and citable, but under the same rule: it is
evidence about itself, never about a telemetry source, and so is anything computed with it,
even together with queried telemetry (source `table`: a finding citing it cites no telemetry
beside it, `imported_data_scope`). Draw its columns with
`plot_data(kind=..., table={"dataset": "d7", "columns": ["share"], "labels": "road_type"})`:
every kind but `line` and `histogram_heatmap`, intervals taken from the table's declared ones,
the same limits. The panel illustrates; cite the table's cells as statistics (`evidence`).

The spec's separate plot_values entry does not exist: `plot_data` takes `kind` and `data`
for every non-time-series form.

## Which kind

| Question | `kind` |
|---|---|
| How does it move over time? | `line` (`series`, or `data` with a `ts` column) |
| What shape is the sample? | `histogram`, `ecdf` |
| Do two samples differ, and where? | `qq` (exactly 2 columns) |
| How heavy is the tail? | `quantile_curve`, `ccdf` |
| How large is each category? | `bar` (one column plus `labels`) |
| Several series per category | `bar_grouped` (2 to 4 columns sharing `labels`) |
| How did each category change against a baseline (ratio, % change, before/after)? | `bar` / `bar_grouped` with `scale="ratio"`; never bars of ratios or % change from zero |
| A matrix of values | `heatmap` |

**Red flag**: values that are ratios, indices, % change or "x / baseline" are not amounts.

Bars of amounts are sorted descending with a zero baseline, never truncated, never log. Values
that are ratios (a / b, now / baseline, 2024 count / 2021 count; % change as 1 + pct/100) are not
amounts: say so with `scale="ratio"`. They are drawn on a log axis centred on ×1 with a marked
no-change line, bars growing up or down from it, so ×2 and ×0.5 read as equal changes; every
value must be > 0. Nothing switches the scale for you: the declaration is yours; linear bars
that look like ratios (unit "a / b", ratio, x, vs; question naming a ratio or change) warn
`ratio_on_zero_baseline`. There is no dot or slope form: for two time points, draw the two amounts
as `bar_grouped`, or their ratio with `scale="ratio"`. Both forms draw a value axis with ticks and the unit, and a value on each bar up to 12 categories.
`intervals={column: [[lo, hi] | null, ...]}` adds a whisker per bar (e.g. a confidence interval). Missing values
(`null`, empty CSV cell) are gaps in lines, dropped and counted in distributions, "no value" in
bars: never zero.

A line panel's result states `series: ["label: n=.., missing=.."]`: missing counts the steps of
the panel's grid where that line has no value from you. The panel's coverage rug marks exactly
those steps "no value supplied"; supplied data has no source, so nothing else about coverage
(lifecycle, scrape loss, settling) is inferred. Report n and missing with any number you read off
the panel.

Say what the numbers are when you know it: `metric_type` (gauge, counter, ...), `unit`,
`bounds_lo`/`bounds_hi`. Without a type the line is drawn under the cautious model: never merged
across time (it may be a percentile), with a "type undetermined" note, and "type unknown, may need
rate()" when every series only rises. Without a unit the axis reads "unit unknown".

## No pie charts

Pie, donut, radial, sunburst and 3-D forms are never rendered, with no flag or override. A
`kind` of `pie`, `donut`, `doughnut`, `radial`, `sunburst` or `3d_pie` fails with
`refused_form` and nothing is drawn. Do not retry with another spelling. For parts of a whole,
call again with `kind="bar"` and state the total in the question. For parts over time, use
lines or one panel per part; stacked areas are not offered either.

## Limits

Over a limit the call is refused with `over_limit`; nothing is truncated for you. Split or
aggregate first, then call again.

| Limit | Value |
|---|---|
| Lines per plot | 5 (6 to 8 columns: one call per group of 5; more than 8 is refused) |
| Samples per distribution plot | 4 |
| Points per time series | 100 000 |
| Values per sample | 1 000 000 |
| Bars | 50 |
| Heatmap | 100 rows by 100 columns |
| CSV text | 5 MiB, comma delimiter only, no file or URL input |
| Label length | 80 characters |

Values must be finite numbers: `NaN` and `Inf` are `not_finite`. Time is epoch milliseconds or
ISO-8601 with timezone, strictly increasing. A refusal opens with its code (`refused_form`,
`over_limit`, `not_finite`, `ts_not_increasing`, `compute_unavailable`) and names the series or column and the index
that failed.

Advanced model features are off unless you pass `compute` naming one. No compute server exists
yet, so any `compute` value fails with `compute_unavailable` and nothing is drawn; drop the field
to draw the plain chart. A server being attached would not opt you in.
