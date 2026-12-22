# Marks: inputs, preconditions, what to say

`show(dataset, question, mark=...)`. `question` is required. The answer returns `{panel, url,
warnings, auto?, drawn_dataset?, y_range_notes?, reframings?, context?, suggest?}`: read
`warnings` and `auto` before describing the panel; `drawn_dataset` is the rate drawn for a
counter, the handle to analyse further.

## Time series

| Mark | Input | Preconditions | Say when citing |
|---|---|---|---|
| `mark="auto"` | series dataset | at most 5 lines (the series budget); more: fleet view for members of one group, else 4 lines + an "others" band, said in `warnings` (percentiles refused) | step, envelope = min/max within each step, caveats (gaps, settling). A counter selector is drawn as its rate (`auto` says so); `raw=true` draws the running total |
| `mark="spc"` | series, after `analyze` | at most 5 series; not a percentile, distribution or raw counter; `windows=[{start, end}]` is the baseline (at most one) | the baseline window, centre and limits, n_eff, which points are signals |
| `mark="seasonal"` | series, after `compare_seasonal` on it. Refused on a percentile series or distribution: the latency comparison is one window histogram per cycle, not a curve, so there is no seasonal panel; its `draw` gives the calls instead (now's dataset and each cycle's `dataset`, `start`, `end` with `mark="histogram"`, `windows=[{start, end}]`) | enough history (3 usable cycles) | the reference chosen (cycles, timezone, excluded), the band, flagged points |
| `mark="fleet"` | many series of one metric, after `fleet` (or directly) | at least 5 members, one unit, not percentiles | member count, the SPC band (median ± 2σ/3σ of the tests' pooled robust σ) and flag threshold, named outliers with kind and effect (transients: their episodes), churn, missing share; the quantile view's missing-member bounds |
| `mark="spectrum"` | series | at most 5 series; not percentiles or raw counters | only significant peaks with interval; the periods it cannot see (`limits`) |
| `mark="spectrogram"` | series | `segment` between 16 steps and a quarter of the range; `overlap` default 0.5 | the segment length |
| `mark="littles"` | the concurrency dataset from `check_littles_law` | the check ran on it | the discrepancy first (L vs λW per window, ratio strip), then the verdict |
| `mark="bar"` | labelled values (plot mode `kind=bar` once it lands) | at most 50 bars; the baseline is always zero and the scale linear (a non-zero or log axis is refused) | sorted descending unless `order="given"`; horizontal when a label exceeds 12 characters or there are over 12 bars; value labels up to 12 bars; a missing value reads "no value", not zero |

A filtered dataset (`filter`) is drawn with the raw series as context; `view` picks the default
(overlay | filtered | removed | raw). State the filter and why.

## Distributions (from `query_distribution`)

| Mark | Preconditions | Use for |
|---|---|---|
| `mark="heatmap"` (the auto default) | at most 12 series (small multiples) | latency over time: where requests are, how the body and tail move |
| `mark="percentiles"` | `quantiles` 1-4 of 0.5, 0.9, 0.95, 0.99, 0.999 | "p95 over time": per step the SOURCE bucket holding q, drawn only where n >= 10/(1-q); never interpolated |
| `mark="histogram"` | `windows` 1-4 time ranges `[{start, end, label}]` | opens on: spike vs baseline shape, n per time range |
| `mark="ecdf"` | `windows` 1-4 | opens on: shares below each edge, time range against time range |
| `mark="quantile_curve"` | `windows` 1-4 | opens on: inverse ECDF as bucket boxes, the honest "percentile curve" |
| `mark="ccdf"` | `windows` 1-4 | opens on: tails, P(X > x) on log-log, exact at bucket edges |
| `mark="qq"` | `windows` exactly 2 | opens on: quantiles of time range 1 (x) against time range 2 (y) as bucket boxes, y = x reference: before vs after a deploy |

The last five are not five panels: each is the opening view of one distribution panel that
carries all of them as toggles (Q-Q with two time ranges). One panel per question about a dataset
and its time ranges; name the toggles that answer adjacent questions (CCDF for the tail) instead
of drawing another panel. A `show` with another of these marks on the same dataset and time ranges
as an open panel switches that panel's view (`reused: true`, same panel id) and records the
question as that view's title; a second panel is for another dataset or other time ranges.

The number behind a distribution claim is `fraction_over(dataset, x, start, end)` (exact at a
bucket edge, bounded inside one, Wilson interval, n): cite its `evidence`, draw the heatmap or
the CCDF view as the picture.

## Code outputs and fits

Code outputs (`code:<node>/<name>`) are drawn as produced, with their declared interval as the
band. A fit is not drawn: show its `_prediction` dataset, or cite its parameters.

## Refused or corrected conventional charts

| Convention | Why it is wrong | What happens instead |
|---|---|---|
| average / max / sum of percentile series, `avg_over_time` of a p99 | a percentile of percentiles is not a percentile; averaging p90s over a day overstated it by 68.5% in the canonical example | refused; aggregate the histogram, take the quantile once |
| 100 lines for 100 pods | nobody can read spaghetti; outliers hide | series budget error; `fleet` band plus named outliers |
| dual y-axis | the visual relation depends on two arbitrary scales | two panels, or `suggest_y_view(panel, mode, label, reason)` with `mode="indexed"` |
| autoscaled y on a flat signal | a 0.2% wiggle fills the panel | reference range by default; zoomed views are labelled |
| p99 from 40 requests | not meaningful (needs n >= ~1000) | drawn only where n suffices; low-n buckets faded |
| interpolating across gaps | invents data | gaps stay gaps; missing data is shown |
| stacked non-additive series (ratios, percentiles) | the stack height means nothing | refused |

An override exists only at explicit user request and renders as a caveat on the panel.
