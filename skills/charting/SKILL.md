---
name: charting
description: This skill should be used when choosing how to draw telemetry in Telemetry Nerd: before calling show, show_binding, suggest_y_view, set_overlays, show_marginal or reframe, or when asked to "chart this", "graph latency", "plot the p99", "show all pods", "compare with last week", "show the distribution", "heatmap", "why does this chart look flat", "zoom the y axis", "log scale", "dual axis", "small multiples", "which chart", "put these on one chart". Gives a decision table of which view answers which question.
---

# Charting: which view answers which question

Every panel answers one explicit question (`show(dataset, question)`, principle 5); phrase the
question first, then pick the view that answers it. The chart is evidence only for that question.
The rules below apply principles 3, 10 and 11 (`docs/principles.md`).

## Ad hoc or investigation

When the user only wants to see something ("graph p99 of checkout", "show me CPU for the last
day") and asked no why, `query` then `show(..., target="charts")`: the panel goes to the Charts
page (panels only, newest first) and the active investigation is not touched. Still pass a
`question`, and still state what the graph shows and its caveats. When they ask why, or you start
forming hypotheses, use an investigation (triage skill): `workspace_promote(panel)` turns a charts
panel into one. Findings, hypotheses and gaps are refused on the Charts page.

To tidy up: `panel_close(panel | panels)`, `group_close(group)` and `charts_clear()` close (the
UI x; kept, never deleted). `panel_reopen(panel | panels)` and `group_reopen(group)` undo a close
(the user's "Closed" list in the UI does the same); reopening an open panel or group is a no-op,
an unknown id reopens nothing. `charts_clear` only clears the Charts page; an
investigation's panels are evidence and are refused. `workspace_get` lists `groups` and
`closed_panels`.

## Binding rules

- **Never average percentiles** (principle 10), across series or time. Aggregate the histogram, then draw
  the distribution or take the quantile once. A percentile series is refused by fleet, SPC
  (`analyze`), spectrum and filters; `compare_seasonal` re-fetches the histogram per cycle
  (summary quantiles are refused).
- **Histograms first** for latency: `query_distribution` then a heatmap; percentiles only on
  request, drawn as the bucket that holds q and only where n >= 10/(1-q).
- **Series budget**: at most 5 lines; distributions as at most 12 small multiples; many members
  of one metric is a fleet (band plus named outliers), never spaghetti. Over the budget, `show`
  chooses and says so in `warnings`: the fleet view for members of one group, else the 4 most
  outstanding series plus one grey "others" band (named). Repeat that cut in your answer.
- **No dual y-axes**: series of different scales go to an indexed y-view or to two panels.
- **Units and bounds are checked**: pass `unit` only when it can be vouched for (ratio vs %, s
  vs ms); fix a wrong unit with `catalog_write`, never by relabelling. `bounds_lo` /
  `bounds_hi` assert natural bounds of a derived expression (0 and 1 for a fraction); they
  override the catalog, so assert only what physically holds.
- **Counters are drawn as rates**: `show` on a counter selector draws a new rate dataset and
  returns it as `drawn_dataset`; run `analyze`, `spectrum`, `fleet` and `filter` on that
  handle, not on the counter (they refuse raw counters).
- **Query windows are `[$__rate_interval]`**: write `rate(x[$__rate_interval])`, not a fixed
  `[1m]`/`[5m]`, for anything you will `analyze`, judge or compare. It is the shortest query
  window the series interval allows at the query step; a query window spanning many steps smooths
  the series so neighbouring points share data: few independent values (effective n),
  `insufficient_data`, a short surge flattened. A longer query window only when the question is
  about that window. Terms: `docs/glossary.md`.
- **Ratios are not amounts**: values that are ratios, indices, % change or "x / baseline" are
  never bars from zero; draw them with `plot_data(kind="bar", scale="ratio")` (plot-mode skill).
- **Look, then claim**: a chart catches wrong joins, gaps and units before a statistic does.

## Decision table

| Question | Data | Call |
|---|---|---|
| What does this signal do over time? | `query` (counter selectors are drawn as rates) | `show(dataset, question)` (auto: mean line + min/max envelope) |
| How are latencies distributed over time? | `query_distribution` | `show(dataset, question)` (auto: heatmap) |
| How did the p50 / p95 move (only where n suffices)? | distribution | `show(dataset, question, mark="percentiles", quantiles=[0.5, 0.95])` |
| Spike vs before: did the distribution change shape? | distribution | `show(dataset, question, mark="histogram", windows=[spike, baseline])` (opening view; see below) |
| Did the whole distribution shift or scale between two periods? | distribution | opening view `mark="qq"`, `windows=[before, after]` (on `y = x`: same; above: the second is larger) |
| How heavy is the tail? | distribution | opening view `mark="ccdf"`, `windows=[...]` |
| What share of requests was slower than X? | distribution | `fraction_over(dataset, x)` (the number), then the heatmap or the `ccdf` view as the picture |
| Is it stable, shifted, drifting, in control? | series, after `analyze` | `show(dataset, question, mark="spc")` |
| Unusual for this hour / weekday? | series, after `compare_seasonal` | `show(dataset, question, mark="seasonal")`; latency (percentile series, distribution): no seasonal panel (`mark="seasonal"` is refused): cite `share_over.evidence` and make the calls in its `draw` (`mark="histogram"` on now's dataset and a cycle's, each with its window) |
| Which pods / nodes are off? (many members) | series, after `fleet` | `show(dataset, question, mark="fleet")` |
| What periods does it contain? | series | `show(dataset, question, mark="spectrum")` |
| Do periods come and go? | series | `show(dataset, question, mark="spectrogram", segment="30m")` |
| Do concurrency, throughput and latency agree? | the concurrency dataset of `check_littles_law` | `show(dataset, question, mark="littles")` |
| Is the service healthy, what moved first? | a binding | `show_binding(source, kind, key, range)` to look (one panel group, shared time axis), then `binding_verdict(group=pgN)` for the answer |
| Successes vs failures latency | histogram-backed dataset | `split_outcome(dataset)` |
| Trend without noise / spikes without the baseline | series | `filter(dataset, kind, period, reason)`, then `show` |
| Is now's value distribution different from before? | a time panel | `show_marginal(panel, reference="previous" \| "week" \| "profile")`; profile: plain series, step at most 1h, both sides hourly means; say requests vs per-step samples, with n |
| How did each category change against a baseline (ratio, % change, before/after)? | values you computed | `plot_data(question, data, labels, kind="bar" \| "bar_grouped", scale="ratio")`: log axis centred on 1; % change as 1 + pct/100 |
| Same time range last week? | a time panel | `set_overlays(panel, ghost=true)`, `show_marginal(panel, reference="week")`, or `suggest_y_view(panel, mode, label, reason, baseline)` with `mode="indexed"`, `baseline="week"` |

**One distribution panel, several views.** `histogram`, `ecdf`, `quantile_curve`, `ccdf` and
`qq` (two time ranges) are the *opening view* of ONE distribution panel: every such panel carries
all of them as toggles (histogram | ECDF | quantile | CCDF | Q-Q). Draw one panel per question
about a dataset and its time ranges, pick the mark that opens on the view answering it, and tell
the user which other toggle answers an adjacent question (CCDF: how heavy the tail is; ECDF: what
share is below a value; quantile: the value at p99; Q-Q: did the whole distribution shift). Draw a
second panel only for another dataset or other time ranges. `show` enforces this: another of these
marks on a dataset and time ranges an open panel already draws switches that panel's view and
answers `reused: true` with the same panel id; your question becomes that view's title (the
title follows the active view; a view without a question gets a neutral "<metric> distribution,
<time range>").

Details per mark (requirements, refusals, what each draws): `references/marks.md`.

## Y-views and overlays

The default y range is the **reference range** (data, normal range when the panel opted in to
the normal band, physical limit), so a small wiggle on a large signal looks small. Offer other views; the user picks:

- `suggest_y_view(panel, mode, label, reason)`, at most 4 per panel, `reason` one line:
  `mode="meaningful"` (percentile panels: drop low-n buckets that squash the axis),
  `mode="log"` (positive data over more than 2 decades), `mode="indexed"` with
  `baseline` window | previous | week (compare different scales; never a dual axis),
  `mode="zero"`, `mode="data"` (zoomed, always labelled), `mode="band"` (lo..hi),
  `mode="typical"` (observed p1-p99 from `catalog_scan`); also `mode="reference"` and
  `mode="semantic"` (natural bounds). A fleet panel takes only zero, data, reference, semantic
  and band.
- `set_overlays(panel, normal, limit, ghost)`: the seasonal normal band, the physical limit line
  (a `bounded_by` metric), last week as a faint ghost. Only the flags passed change; limit
  defaults to on where the data exists, ghost to off (it fetches last week).
- The normal band is a **compute feature** (model output from the operating profile), off by
  default: opt in with `show(..., compute=["normal"])` or `set_overlays(panel, normal=true)`
  when "is this value normal for this hour?" is the question. The marginal (`show_marginal`),
  filters and analysis marks (spc, fleet, seasonal, littles, spectrum, spectrogram) are compute
  too; making the call is the opt-in. With no compute server attached (`TN_COMPUTE=off`) any
  opt-in fails with `compute_unavailable`: say so, and draw the plain chart without it.
- `reframe(panel, index)`: accept a proposed reframing (available instead of free memory, used
  as a share of its limit). Propose it in the reply first.
- Never re-query to hide an outlier: change the view, keep the data. Gaps stay gaps (principle
  11).

## Panel groups and fleet views

`show_binding` draws a RED / USE / Little's law binding as one group (`pgN`): one range and step,
linked crosshair, each role in its natural form (rates, error ratio with a Wilson band, latency
heatmap, utilization on 0..1, saturation with its limit). A fleet panel offers the user four
views: SPC band + outliers (default), spread (quantiles), member x time heatmap, small multiples
of the top outliers; say which one shows the point being made. The SPC band is the reference the
outlier tests use (median ± 2σ/3σ, robust σ pooled ±6 steps; `band_window` for a calmer band):
cite flags from the `fleet` summary, never "outside the band" (a point beyond 3σ that no test
flagged is not significant at fleet-wide 1%, and the panel says so). A coloured member line is
consistently off, shifted or drifting; a grey line with coloured, bracketed segments is a
transient. The quantile view is descriptive, with missing-member bounds where members did not
report (principles 8, 9, 11; `docs/principles.md`).

## Legend names

Legend and tooltip names come from one place, `ui/src/chart/seriesNames.ts`. A single series is
named by its human label (`friendly_name`, `name`, `display_name`, `title`, bare), else its
metric, else "total". Several series show the fewest varying labels that tell them apart, bare when
one suffices (best first: `friendly_name`, `service`, `app`, `pod`, `instance`, other labels, then
infrastructure labels `job`, `host`, `domain`, `entity`), `k=v` only when no single label does;
identical names get ` #2`, ` #3`. The full label set stays on hover and in the series table, so
cite a series by its name and look labels up there rather than expecting them in the legend.

## Render budget

The server sends about one bucket per pixel (min/max preserving). Keep `step="auto"` unless the
question needs a particular query step; a fine step over a long range breaks the budget (about 2 points
per pixel, 100 ms), which is logged as `render_budget_exceeded` and drawn coarser. Never ask for
a step below two series intervals (scrape intervals, for scraped metrics): it invents detail
(`fake_resolution` caveat).

## After drawing

Share the panel id as a clickable link: the answer's `url` (`<ui>/#/w/<workspace>/p/<panel>`; it
opens the panel in its own workspace, whatever another browser tab shows) and `highlight(object,
note)` it; read `warnings`, `auto` (what was transformed) and `y_range_notes`. Mark onsets and deploys
with `annotate`. A chart supports a finding as `{kind: "panel", panel}` evidence only for its own
question (see `evidence`). On the first panel drawn in a session, also try opening the workspace
in the browser (`open <url>` on macOS, `xdg-open <url>` on Linux; silently just link it if that's
unavailable) — the user shouldn't have to ask; later panels in the same session just get the link,
the tab is already open.

## Additional resources

- **`references/marks.md`**: every mark with its inputs, preconditions, refusals and what to
  say when citing it; the conventional charts that are refused and why.
