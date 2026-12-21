# Series Bundles, Localized Caveats, Missing Data — Design

Status: approved in brainstorm 2026-10-01/02. Next: implementation plan.

Related: `docs/telemetry-graphing-guide.md` (§3, §5 Hartmann/SfE), `docs/data-source-quirks.md`,
spike `telemetry-nerd-1h9.10` (per-source missing-data semantics), MVP spec §3.1–3.2, §6.

## 1. Problem

"No info" is information. Today a missing bucket is a null that breaks a line (easy to miss; an
isolated point vanishes), heatmaps draw "no data" and "measured zero" identically, a failed fetch
chunk fails the whole query, and sources silently fill gaps (Prometheus lookback) or extrapolate
(`rate` edges). Caveats are free-text strings with no location. Claude cannot see coverage at all.

Missingness is rarely random: the pod that stops reporting is often the sick one. A group band over
the survivors looks healthy *because* the sick members dropped out.

## 2. Goals and non-goals

Goals:
1. Every dataset carries, next to its values, typed **companion series** describing them; the first
   is `bucket_state` (coverage and trust per bucket).
2. Companions survive aggregation and op chaining by declared rules; never silently lost, never
   silently presumed valid.
3. Caveats are structured and **localized** (`where`): drawn on the graph only when present,
   always listed in the footer, visible to Claude and to the findings validator.
4. Missing/untrusted data is visible: stepped lines, coverage rug, heatmap column textures, group
   cloud thinning, window-view coverage badge, hover hints.
5. Each source adapter declares how its backend fabricates, drops or extrapolates data, verified by
   fixtures.

Non-goals (this spec): further companion kinds (`over_threshold`, `count` strip, estimator bounds)
— they get small add-on specs on this framework (beads `4ok.11/12/15/16/18`); tier-2 sandbox
propagation beyond the declaration contract; logs/non-Prometheus sources.

## 3. Series bundles

### 3.1 Shape

`FetchResult` becomes `Bundle`:

```
Bundle {
  primary:    pa.Table           # BUCKET_SCHEMA or distribution schema (unchanged)
  companions: {kind: pa.Table}   # keyed (ts_ms, series_id[, bucket]) on the primary's grid
  series:     pa.Table           # SERIES_SCHEMA + first_seen_ms, last_seen_ms, resolution_ms
  caveats:    list[Caveat]       # §4
}
```

`partial: int` on `FetchResult` is subsumed by `bucket_state` + `unknown` spans.

### 3.2 Companion registry

One entry per kind:

| member | contract |
|---|---|
| `schema` | Arrow schema of the companion table |
| `merge(members)` | combine across series for one bucket (group-by, `sum by`, group views) |
| `coarsen(buckets)` | combine across time (coarser step, LOD) |
| `caveats(table, series)` | produce localized caveats |
| `visuals` | default related marks (rug, strip, linked panel) |

Implementation note: while `bucket_state` is the only kind the registry is the tuple of kind names
the per-op policies (§3.3) must cover (`model/companions.KINDS`); callers use its schema, `coarsen`
and `from_bucket_state` directly. The per-kind entry above is introduced with the second kind.

### 3.3 Chaining through ops

Every op declares, per companion kind:

- `carry` — op doesn't change bucket meaning (filters, unit conversion)
- `recompute` — via `merge`/`coarsen` (group-by, resample, aggregation)
- `derive` — op computes it itself (e.g. `fraction_over` emits `over_threshold`)
- `drop` — removed, with caveat `companion_dropped:<kind>:<op>`

Undeclared ⇒ `drop` + caveat. A test enumerates registered ops × kinds and fails on undeclared
pairs, so new ops must decide. Lineage (MVP §3.1) means a derived point traces back to its inputs'
companion state.

An op may emit several kinds (latency `heatmap`: distribution + `bucket_state`; `fraction_over`:
`over_threshold` + `bucket_state`). The panel draws the primary mark plus each kind's related marks,
**only when the kind has something to say** (all-ok `bucket_state` draws nothing).

### 3.4 Claude

Per-kind compact summaries via the existing summary path (`core/summary.py`): for `bucket_state`
— coverage %, longest gap, silent members, resets, unknown spans with reasons. Bulk companion
tables never enter Claude's context.

## 4. Localized caveats

### 4.1 Model

```
Caveat {
  code:     str                       # registry key, e.g. missing_data, low_count, y_zoomed
  severity: info | warn | blocks_claim
  message:  str                       # human text, already scoped
  where:    { spans: [[t0, t1]]?, series: [id]?, values: [lo, hi]? } | null
  source:   bucket_state | validator | op:<name> | source_profile
}
```

`where = null` ⇒ whole panel (footer only).

### 4.2 Visual forms

| code | localizer |
|---|---|
| `missing_data`, `untrusted_data` (from `bucket_state` ≠ ok) | coverage rug, heatmap column textures, cloud thinning |
| `silent_members` | listed beside outliers + group rug row |
| `low_count` | faded segments/cells (exists) |
| `y_zoomed` | badge + context strip (exists) |
| `reset`, `interval_change` | ↺ marker on plot / tick on axis |
| `smoothed` | label on line + raw envelope beneath |
| `estimated_counts`, estimator bounds | interval bars / bound band |
| `companion_dropped` | footer only |
| `left_and_rejoined` (from the `bucket_state` flag) | rug hover hint; panel caveat located on the series and silence |
| `membership`, `left_and_rejoined`, `claim_scope`, `scope_mismatch`, `metric_mismatch`, `labels_unchecked` (findings, §4.4) | finding caveats (text) |

### 4.3 Footer and linking

Provenance footer lists every caveat. Hover footer entry ⇒ highlight its `where` on the graph; hover
a localized mark ⇒ show its caveat.

### 4.4 Findings

A finding whose claim time range/series overlaps a `blocks_claim` caveat is rejected with a hint
(name only series with data, narrow the window, or cite evidence that contains the claimed
series). `warn`/`info` caveats in the time range are copied into the finding's caveats. Rules
(`core/coverage_check.py`, `core/claim_scope.py`):

- **Which series.** Coverage is judged per series, never pooled (Σobserved / Σexpected over a
  fleet hides one silent pod and lets one bad pod block everything). The claim is about the
  evidence series that `scope.selector`'s label matchers name (`=`, `!=`, `=~`, `!~`; a regex
  is fully anchored and `.` matches newlines, as Prometheus compiles `^(?s:re)$`; a missing
  label reads `""`). They are read from a plain selector, a bare metric name, or the one
  selector inside an expression that keeps its series' labels (`rate(x{pod="a"}[5m])`,
  `sum by (pod) (...)`, `x offset 5m`, `@`, subqueries). Series carry no `__name__`: a name
  matcher is checked against the dataset's metric when its expression has one, else a `warn`
  says it was not checked. A matcher on a label no evidence series carries (aggregated away) is
  moot when `""` satisfies it, else not applied, with a `warn` (`claim_scope`). An expression
  with operators, label rewriting, `count_values`, several selectors, an invalid regex or RE2-only
  syntax (POSIX classes, `\p`) is not read: every evidence series, with an `info` saying why.
  These notes are kept on clean data too.
- **Evidence of several metrics.** An evidence dataset of another metric (`metric_mismatch`) is
  skipped with a note; the claim is blocked only when no checked evidence dataset is the claimed
  metric. Label matchers that match no series of a dataset of the claimed (or an unknown) metric
  block (`scope_mismatch`: the claim names series this evidence lacks). When no label matcher
  applies to any checked dataset (`labels_unchecked` on all), nothing checked the claimed series
  and the claim is blocked, saying so. Identical `claim_scope` notes are said once per finding.
- **One series.** The whole claim time range counts: < 50% of expected samples, or any `unknown`,
  blocks; less warns. Time before its first sample and after its last is unobserved (that it
  did not exist yet, or left, is a negative claim not provable from this evidence; principle
  9, `docs/principles.md`): it counts against coverage, and the caveat says "no samples before T / since T in this
  evidence" with the alternatives (may not have existed yet or was not scraped; may have left or
  may return after the time range), never that it was missing, not born or ended, plus a hint to
  check a wider time range (`count by (pod) (<selector>)`).
- **Several series.** Each is judged over its own span in the time range: from its first sample
  when the silence before it in the time range lasts ≥ `LONG_GAP_MS` (or it comes after the
  window), to its last when the silence after it (to the data's end) does; shorter silence at
  either edge is lost scrapes and counts as missing. Long edge silence is membership change, not
  loss (a series first seen after the time range is named too, not dropped): named in a
  `membership` caveat with the alternatives above and a hint to check whether
  set(<identity label>) per bucket (`pod`, `instance`, `host`, `container`, `node` preferred,
  else the most distinct label; `count by (pod) (<selector>)`) is consistent over a wider time range.
  An `unknown` bucket anywhere in the time range (also before the first sample: `unknown` beats
  `absent`, so the span itself is unknown) makes the member untrusted and never reads as
  membership. Members silent, under 50%, or untrusted are named (`MAX_NAMED` per list, with
  totals) in a warning; the claim is blocked only when more than half of the members alive in
  the window are such, or none is alive in it.
- **Left and rejoined.** Silence `bucket_state` flagged `left_and_rejoined` (§5.1) reads "X left
  and rejoined: no samples for d (T0–T1); samples on both sides, ... Cause undetermined: a restart
  with the same labels, a flapping target or a scrape outage" (`left_and_rejoined`, warn; inside
  the block or warn message for one series). The claim check reads the flag, never re-judges run
  lengths. It still counts as missing; shorter silence is loss, and silence at an edge is
  membership above, never a rejoin (principle 9). Whether set(<identity label>) per bucket is
  consistent over a wider time range is the follow-up check.
- `post_gap_spike` warns per series (named on several-series claims). No rule aggregates a
  percentile or coverage across series.

### 4.5 Migration

Existing string caveats (`low_count`, `estimated_counts`, `metadata_coverage:…`, …) map to codes
with `where = null`. Producers add `where` as they are touched. API keeps a `caveats` list; UI
accepts both shapes during migration.

## 5. `bucket_state` (first companion)

### 5.1 Per series, per bucket

| field | meaning |
|---|---|
| `observed` | samples in the bucket (today's `count`) |
| `expected` | step / series' own sample interval (see below) |
| `state` | `ok` · `partial` (observed/expected < 0.9) · `empty` (alive, 0 samples; also after the last sample, which cannot tell a series that left from one that will return) · `absent` (before the first sample in the time range: not alive yet; trailing silence is `empty`, principle 9) · `unknown` (fetch failed, outside retention, source can't tell) |
| `flags` | bitmask: `reset`, `interval_change`, `stale_marker`, `source_filled`, `post_gap`, `cadence` (an `unknown` skipped bucket: cadence or periodic loss), `left_and_rejoined` (64: an `empty` bucket in a silence bounded by samples on both sides, with no `unknown` bucket in it, at least max(`LONG_GAP_MS` = 5 min, `REJOIN_INTERVALS` = 5 × the gap's local series interval) long, counted cautiously as its 0 buckets × step; presence mode takes the step as the interval. 5 min is Prometheus' default lookback delta: past it the series drops out of instant queries, i.e. it left the set the source returns, and came back. Shorter is a few lost scrapes. State unchanged: it still counts as missing) |
| `reason` | for `unknown`/`source_filled`: short code from the source profile or error |

Series interval `I` (samples mode) is judged **locally**, from the gaps between the series'
non-zero buckets, so a series whose scrape rate changes within the time range is judged against the
rate it has at that point. For each gap (non-zero bucket p to the next one, n) there are two
neighbourhoods: the 16 gaps ending at p and the 16 after n. Each estimates `I` = Σgap / Σsamples
over its gaps, leaving out holes (gaps over 2 × the centred median gap; bucketed gaps snap to whole
steps, so a mean, not a median, gives a fractional interval). With fewer than 2 usable gaps a
neighbourhood falls back to the other one, then to the whole series. The gap (its 0 buckets and
the bucket n) takes the neighbourhood whose `I` is nearer the gap's own time per sample (gap /
samples in n): either side of a rate change reads at its own rate; a hole lies above both and
reads at the slower one.

A neighbourhood is **slower than the step** when `I` > 1.25 × step with at least 2 gaps longer than
the step; a gap is slower when either neighbourhood is. The window edge is the series' first (last)
non-zero bucket. A neighbourhood cut short by it (fewer than 16 gaps between the edge and the gap)
rests on few gaps, where one sample spilled across its boundary moves `I` by 1 / Σsamples: it reads
slower only if it still does with one sample more, or if the series' first (last) 16 gaps do. Lost
scrapes look like slowness: k of them among n gaps of a step-rate stretch give `I` = (n + k) / n ×
step, slower than the step once k > n / 4. A 16-gap neighbourhood needs 5 before it hides them; a
shorter one fewer (3 within 11 gaps), so slowness resting on fewer than 16 gaps must not be granted
more easily than that, at the cost of a marginally slower stretch shorter than about 16 gaps at the
edge (20 s scrapes at a 15 s step) reading `empty` in its 0 buckets: a hidden loss is worse than a
false `empty`. A **step-rate run** is not slower than the step, wherever it lies (window edge or
mid-series, e.g. 15 s scrapes before or between 60 s ones at a 15 s step): the neighbourhood
reaching across the rate change reads slow, and "slower if either side is" would hide a scrape
lost within 16 gaps of the change (bmt; 9li had fixed only the edges). A run is a maximal sequence
of gaps of at most two steps per sample with no two consecutive ones longer than the step (a lost
scrape is one such gap, next to step-length ones or to the longer gap that opens a slower
stretch; a slower stretch has consecutive long gaps or longer ones and bounds the run). A hole
(one gap over two steps per sample), or two long gaps in a row (a loss, a sample, a loss; a loss
next to the skip of a slightly slower cadence) with ordinary gaps on both sides, lies in the run,
whose rate is judged without its holes; a genuinely slower stretch only two gaps long therefore
reads as losses (the cautious side). It counts with 2 gaps or more when it is at the step's rate even
with one sample fewer (Σgap / (Σsamples − 1) ≤ 1.25 × step), so a short marginally slower stretch
keeps its cadence. A gap also needs the run to be at the step's rate locally: the 16 gaps
before it, or the 16 after it (holes left out), have Σgap / Σsamples ≤ 1.25 × step. Judged only
over the whole run, a slower stretch next to a step-rate one (1.5 ×, its long gaps isolated; 1.67 ×,
bridged pairs) joined it and every skip read `empty`; locally it falls back to the neighbourhood
rule and keeps its cadence, except the last few skips next to the step-rate stretch (where the change
lies is ambiguous within a few samples). Its gaps take the run's interval and are not slow. This only takes slowness
away. (The run rule replaced 9li's edge CUSUM: it is cheaper, and the 200 series × 1440 bucket
benchmark went from ≈ 0.17–0.19 s back to ≈ 0.14 s, the level before 9li.)

A **cadence a little slower than the step** (1–1.25 ×, e.g. 16.5 s scrapes at 15 s, e4v) skips one
bucket every r / (r − 1) buckets (r = interval / step): read as losses those were periodic
`empty` everywhere (22 of 240 buckets, coverage 0.908). Its skipped buckets (0s that are not a
paired spill) keep a regular spacing; a step-rate series losing scrapes at random has them at
geometric, irregular spacings, and a lost scrape breaks the spacing around it. So a 0 bucket that
would be `empty` keeps a cadence when its spacings to the neighbouring skipped buckets lie in a run
of 4 consecutive regular spacings and the series' spacings are regular overall (quartiles);
regular: the smallest at least 4 buckets, the largest within max(2, 25 %) of it (jitter moves a
skipped bucket by one). Such a cadence puts 2 samples in a bucket only when jitter exceeds half of
interval − step, which would blur the spacing too: a series with 2-sample buckets in more than
half as many buckets as it has skipped ones is at the step's rate, and its 0s are losses. A loss
recurring at a regular spacing (every n-th scrape) gives the same counts: **undecidable**. The
source's series interval decides: when the interval the mean spacing m implies (step × m /
(m − 1)) is within 5 % of `resolution_ms` (slower than the step) the bucket is `ok`, `expected`
step / I (floor 0.8 instead of 1). Only a configured or learned interval counts: an assumed
default (origin `assumed`) is no evidence (principle 15), recorded per dataset as
`semantics_flags.series_interval_known`. Otherwise it is `unknown` with flag `cadence` (reason
`cadence_or_loss`: "a series interval a little slower than the query step, or a scrape lost at
that spacing"), out of coverage like any `unknown`, never `ok` (that would hide a periodic loss)
and never `empty` (that is the false alarm). Its truth is "`ok`, or one lost scrape", so
consumers read it as such, not as a failed fetch: coarsening (§5.3) and merge (§5.2) count it as a
gap (`partial`, flag kept) wherever anything else in the coarse or group bucket was seen, and
`unknown` only when nothing was; a claim check counts it as a missing sample (expected = the
series' typical count) and warns naming `cadence_or_loss`, never blocks for it as untrusted; the
fleet keeps it out of n and alive like any `unknown`, with the `cadence_or_loss` reason. In a series whose spacings are regular overall a
skipped bucket at most half the typical spacing from the next one is a loss (`empty`; one of the
two is), even where a slower-than-step neighbourhood would hold it within 1.5 × I. Fewer than 5
skipped buckets (a short window, or r near 1) cannot show a regular spacing: `empty`, the cautious
reading. Model and assumption: random losses are not regular over 4 spacings (simulated: a lost
scrape of a step-rate series losing 2.5–25 % at random is read as cadence in ≤ 0.06 % of cases).

In a slower stretch a bucket with samples
is `ok` (never `partial`), `expected` = step / I < 1, and a bucket without is `empty` only once the
time since the series' last sample exceeds max(1.5 × I, I + step) (cadence missed; trailing
silence likewise), else `ok`. Elsewhere every 0 bucket is `empty`, except at about one sample per
bucket (step / I in [0.8, 1.2]): a scrape near a bucket boundary lands in the neighbouring bucket,
so a lone 0 bucket paired with a 2 bucket (either order, only 1s between, each 2 pairing one 0) is
`ok`; an unpaired 0 is a lost scrape. A 2 opening a run (time range start, after a hole or `unknown`
span) pairs with a 0 out of sight and gives no credit to a later 0, except right after a run of
exactly two 0s bounded by samples (one lost scrape next to one that spilled; next to an
`unknown` bucket the run may be longer), whose second 0 it pairs. A 0 still waiting for its 2
at the time range's end, or before a hole or `unknown` span, is `ok` if the series was seen spilling.
There `expected` is the series' samples per bucket over its at-or-faster-than-step gaps, robust
to loss: holes and `empty` buckets' time are left out, and it is re-estimated twice without the
buckets short of the previous estimate (at least 1). A stretch with fewer samples per bucket
therefore reads `partial` and coverage shows the loss (a stretch keeping 1/4 of its samples reads
25 %, not the share of a baseline it pulled down). A bucket is `partial` below expected − max(1,
10 % of expected) − 0.1, the 0.1 for the estimate's error. Coverage Σobserved / Σexpected stays ≈ 1
for a healthy series, jittered or changing rate.

Buckets before the first sample stay `absent`. An `unknown` bucket resets the cadence reference
(what happened inside it is not known), so no `empty` follows a failed span. `interval_differs`
reports the dominant interval: the median over `ok`/`partial` buckets of step / expected.
`interval_change`: a series with a slower-than-step stretch is judged from its gaps: the time per
sample over the 5 non-zero buckets centred on each (Σgap / Σsamples, holes left out; a median of
per-bucket values would flip on a steady ~1.5-step cadence, whose gaps alternate one and two
steps); when that spans ≥ 2×, the buckets split at
the geometric middle and, with 3 non-zero buckets a side and the slower side's lower quartile above
the faster side's upper one, the side covering less of the time range is flagged (with the 0 buckets of
its gaps). Other series compare the counts of the halves of their non-zero buckets (≥ 2×, same
separation rule). The caveat gives each side's interval as its time over its samples. Coarsening
(§5.3) judges `empty` from states: a coarse bucket is `empty` only if none of its sub-buckets is
`ok` or `partial`, never from observed = 0, so a slower-than-step series' within-cadence buckets
stay `ok`.

Limits: a series scraped between 1 and 1.25 × the step reads as above (regular skips `unknown`
or, with a matching series interval, `ok`; with jitter over about a quarter of interval − step its
skips blur and read `empty`), and a step-rate series losing more than about a fifth of its samples
locally (or a slower one showing fewer than 2 gaps over the step) reads as slower than the step,
hiding those losses; bucket counts cannot tell the two apart. A step-rate run next to a stretch
less than 2 × slower is judged together with it. Sustained heavy loss (more than about a fifth of the samples over a stretch)
in a series scraped near or slower than the step can likewise surface as a slower rate rather
than `partial`/`empty`: as `interval_change` when it covers part of the time range, as
`interval_differs` when it covers most of it; at several samples per bucket it
reads `partial`, with coverage showing the loss.

Dataset level: failed spans with error text (never cached; retried on next read).

### 5.2 Merge across series (per bucket)

- `alive` = members not `absent`; `reporting` = members `ok` or `partial`
- `coverage` = Σobserved / Σexpected over alive members that are not `unknown`: `unknown` is
  neither present nor missing (no trustworthy information), so it is out of numerator and
  denominator (1 unknown member of 44: coverage of the other 43)
- `silent` = alive members that are `empty` → listed beside the outliers (source undetermined,
  principles 8 and 11)
- state: `unknown` if any member `unknown`; else `ok` if reporting = alive; else `partial`
  (`empty` if reporting = 0); flags OR-ed
- values computed over reporting < alive carry a `missing_data` caveat ("band over 41/44")

### 5.3 Coarsen across time

Sum `observed` and `expected` over the sub-buckets that are neither `absent` nor `unknown`; OR
flags. An `unknown` sub-bucket is neither present nor missing (no trustworthy information), so it
is out of both sums: a coarse bucket of 9 good minutes and 1 failed one reports the 9 minutes'
coverage, and one that is all `unknown` reports 0 / 0. Merge (§5.2) does the same. State is re-classified from the sub-bucket states, not from
the sums (re-applying jitter tolerance to sums would turn all-`ok` data `partial`): `unknown` if any
sub-bucket is `unknown`; `absent` only if every sub-bucket is absent (absent sub-buckets add nothing
to the sums); `empty` if nothing was observed; `partial` if any alive sub-bucket was `partial` or
`empty`; else `ok`. This keeps coarsening associative and consistent with §5.2.

### 5.4 Fetch failures

`SeriesCache.get` gathers chunks with `return_exceptions=True`; a failed chunk becomes an
`unknown` span (reason = error class/message) for every series in the query, is not stored, and is
retried on the next read. A query fails outright only if **every** chunk fails.

## 6. Source semantics

Each adapter declares a `MissingDataSemantics` profile; values come from `docs/data-source-quirks.md`
and are only trusted once verified there (✅ with fixture).

| property | used for |
|---|---|
| gap filling (lookback / fill policy) | choose queries that cannot fabricate; else `source_filled` |
| staleness markers | `stale_marker`; distinguish series-ended vs scrape-missed |
| rate edge handling (extrapolate / previous sample) | flag partial-window rates; post-gap spike risk (VQ2) |
| scrape-health signal (`up`) | refine `empty` reasons (target down) — later, optional |
| resolution tiers | `interval_change`; per-series `expected` |
| partial responses / warnings | `unknown` spans with source message |
| retention edge | `unknown` (not `empty`) before retention |

Adapter rules:
1. Values come from `*_over_time` / `rollup` over a query window equal to the step, never instant evaluation;
   unavoidable filling ⇒ `source_filled`.
2. Can't tell ⇒ `unknown` with reason, never `ok`.
3. Profile summary shown on the source card and in the provenance footer.
4. Each profile property is pinned by recorded-fixture tests (`1h9.6`, `1h9.10`).

Known current gaps (evidence: `docs/data-source-quirks.md`, bead `1h9.10`): VictoriaMetrics
`increase`/`increase_pure`/`delta` carry a gap's whole change into the buckets whose window reaches
back over it, `idelta` returns the raw sample in the first bucket (`1h9.13`, `mj0`; `rate`, `irate`,
`deriv`, `rate_over_sum` verified unaffected); warnings / `isPartial` are ignored (`1h9.12`).
Profiles are in `sources/semantics.py`.

**Blind spot (`mj0`, undetectable from states).** A gap that straddles the *query time range start*
reads `absent` ("series not seen yet") in the leading buckets, not `empty`, and VictoriaMetrics
still computes the first returned value from the sample before the time range
(`vm__pg_straddle_*`: 615 instead of 15). No state or flag marks that bucket, so the post-gap
caveat cannot cover it. It is indistinguishable from a series that really starts mid-range, and a
magnitude test against the series' typical increase would also flag healthy series (a series
that just restarted, a burst), so it is deliberately not guessed at: documented only. Mitigation
for the reader: start the window a little before the period of interest.

**Samples without a value (`1h9.16`).** A bucket where the derived count observed samples but the
expression has no value (cause unknown: e.g. a window too short for the function) is kept with its
count and null values; null means no value, whereas a non-finite cell is NaN (a positive
observation, caveat `non_finite`). bucket_state (samples mode) reads the samples that arrived
(OK/PARTIAL), never EMPTY, and summaries raise `no_value` (absence; the cause is never asserted).
Values without a count (lookback fill) are still dropped. A series with no value anywhere is left
out and disclosed once as a source note: it cannot be told from a count-query series whose labels
match no expression series.

**Expression path observed counts (decision, `1h9.11`).** A non-selector expression's values come
from a subquery `(expr)[step:res]`; its `count_over_time` counts instant evaluations, which lookback
fills (`subquery_fills_gaps`, verified on Prometheus and VictoriaMetrics), so it is never used as
`observed`. Hybrid, in `sources/observed.py`:

- *Exact where derivable*: one vector selector, label-preserving functions (`rate`, `increase`,
  `*_over_time`, `abs`, `clamp`, `histogram_count`, ...) with literal other arguments, arithmetic
  with literals, aggregations sum/avg/min/max/count/group/stddev/stdvar (by/without), and
  `histogram_quantile(q, ...)` as an aggregation `without (le, vmrange)`. `count` comes from
  `count_over_time(sel[step])` lifted through the same aggregations with `sum`, so its series are
  the expression's own. For an aggregate, `observed` = samples of all members (member coverage
  stays unknown, as today).
  *Binary arithmetic* (`telemetry-nerd-mig`) between two or more derivable top-level vector
  operands (`a / b`, `rate(err[5m]) / rate(total[5m])`, `100 * (1 - a / b)`): `observed` per
  bucket is the smaller of the operands' observed sample counts (a ratio is only as observed as
  its sparser side); series present on only one side are not in the result, as they are not in
  the expression's. Operand count queries are deduplicated, then folded pairwise with
  `((x) <= (y)) or ((y) and (x))`; any underivable operand makes the whole expression cannot-tell.
  Because the min takes the smaller count, a `partial` bucket on the denser operand is hidden:
  only gaps on the sparser side (or full gaps) show.
  *Wrapped binary arithmetic* (`telemetry-nerd-kw4`): the fold passes through label-preserving
  functions and unary signs (`abs(a/b)`, `clamp_max(a/b, 1)`, `-(a/b)`), and an aggregation sums
  the fold of its operand (`avg(a/b)` -> `sum (<fold>)`, `max by (instance) (a/b)` ->
  `sum by (instance) (<fold>)`, `sum by (job) (rate(a[5m]) / rate(b[5m]))`). The caps apply to
  the whole expression: distinct leaf operands are summed across folds after per-fold dedupe (a
  leaf inside and outside an aggregation counts twice: a safe over-count), and the final query
  length. `histogram_quantile(q, a/b)` is likewise observed, as
  `sum without (le, vmrange) (<fold>)`.
  A value in a bucket with no observed sample comes back with count 0 and is settled when the
  dataset is made (`companions.settle_unobserved`, `uup`): it is kept only where bucket_state
  reads the bucket `ok` (a scrape spilled into the neighbouring bucket) and the value is the
  expression's own (every range window longer than the step, or `increase`/`increase_pure`/
  `delta` of a tile: 0, the neighbour carrying the change); elsewhere it is a fill and dropped
  (bucket `empty`), as are instant readings and other functions over a window holding no sample
  (VictoriaMetrics `rate` gives 0 there). Dropping a spilled tile's 0 left its neighbour's two
  scrapes' worth of increase against one bucket fewer (Little's law read lambda 1.4-1.6x high,
  9178611); samples without a value (e.g. `rate` with one sample) are dropped too, never
  counted `partial`. Cost: `fetch` runs the same number of queries, but the count query is no
  cheaper for a ratio: the fold repeats its operands (up to 2^(n-1) `count_over_time` calls for
  the first of n distinct operands), hence the cap below. `fetch_values` (quantile path) adds one
  count query and keeps only values of buckets that observed samples (masks lookback fill on
  summary/gauge series, VM previous-sample values, windows longer than the step).
- *Cannot tell otherwise* (filters/comparisons, `bool`, set operators, vector matching,
  `offset`/`@`, topk, label_replace, nested subqueries, more than
  `MAX_FOLD_OPERANDS` (4) distinct operands or a count query over `MAX_COUNT_QUERY_LEN` (4096)
  characters, unknown functions): the adapter keeps the
  subquery count (it still weights the bucket mean), and `counts_are_observed(expr)` is False:
  consumers must mark those buckets `unknown` + `source_filled` (reason `subquery_fills_gaps`),
  never `ok`. Not derived from the profile: an evaluation count is never a sample count, even
  on a backend that did not fill.

## 7. Rendering

### 7.1 Time series and groups

- **Stepped paths by default** (each bucket = its interval; risers only between adjacent present
  buckets). Connected lines only on explicit request, with a caveat. Applies to Claude's `show()`.
- **Coverage rug** between the plot floor and the x-axis tick labels (small gap below the plot; tick labels stay last), drawn only when any plotted `bucket_state` ≠ ok:
  - rows: the plotted aggregate, plus one per drawn outlier or silent member
  - encoding: tint = ok · grey fill ∝ missing share = partial · solid grey = empty ·
    hatch = unknown · dotted = absent
  - ~8 px per row; the aggregate row always shows `unknown`
- **Discontinuities**: ↺ for `reset`, axis tick for `interval_change`.
- **Group views**: many series are never drawn as lines. Group = **density cloud** (canvas mark: x
  time, y value, intensity = members at that value, normalized by `alive`) + mean line + outliers.
  Silent members thin the cloud and are listed with the outliers ("3 silent"). Cloud design details
  (binning, colormap, outlier rule) belong to the group-view work; this spec fixes only the
  normalization-by-alive and silent-member rules.

### 7.2 Heatmaps

Rug as above, plus in-plot textures on missing columns: dots = `empty`, hatch = `unknown`, a thin dotted mid-line = `absent` (series not born yet; as in the rug). Blank
cell = measured, nothing happened. Partial columns faded like low-n cells.

### 7.3 Window views (histogram, ECDF, CCDF, threshold readout)

Coverage badge ("covers 87% of the time range · 5m missing · 2 resets"), with a tooltip listing missing steps; a mini rug only if real use shows the
tooltip is not enough.
Fractions/counts carry the caveat when coverage < 100%.

### 7.4 Hover hints

On rug cells and textured columns: span · state + reason (from source profile) · observed/expected
at the series interval · last seen · for groups `reporting/alive` and silent ids.

### 7.5 Accessibility

Neutral greys/textures ≥ 3:1 against background in both themes; states distinguished by pattern
(solid / dots / hatch / dotted), never by colour alone.

## 8. Error handling

- Partial fetch failure → `unknown` spans, panel still renders, caveat `untrusted_data` with reason.
- All chunks fail → existing `SourceError` path.
- Source profile property unverified (❓/📖) → treated as "can't tell" for that property: affected
  buckets get `source_filled`/`unknown` conservatively, caveat `source_semantics_unverified`.
- Companion schema mismatch from a producer → op error (bug), not a silent drop.

## 9. Testing

- Property tests for `merge`/`coarsen`: associativity, commutativity, `unknown` absorbs, `absent`
  excluded from denominator, coverage bounds [0, 1].
- Op declaration completeness test (ops × kinds).
- Cache: partial chunk failure → `unknown` span, not cached, retried.
- Source fixtures per backend (from `1h9.10`): lookback fill, series end, reset, scrape failure,
  downsampled tier switch.
- UI unit: rug drawn iff any state ≠ ok; texture per state; isolated sample visible; stepped path
  geometry; hover content.
- Findings validator: claim over `blocks_claim` span rejected; `warn` caveats copied.
- E2E on local stack scenario (`1h9.5`): kill a target mid-range → rug shows `empty` for that
  series, group shows silent member, Claude summary reports the gap.

## 10. Phasing (for the plan)

1. Bundle + companion registry + `bucket_state` computation from existing `count` and the series interval;
   op declarations; summaries. (No source-profile dependency.)
2. Structured caveats + footer index + findings rule; migration of string caveats.
3. Partial fetch failures → `unknown` spans.
4. Rendering: stepped paths, rug, heatmap textures, window badge, hover.
5. Source profiles once `1h9.10` answers land; `source_filled`, `stale_marker`, `interval_change`.
6. Group cloud normalization + silent members (with group-view work).

## 11. Open questions

- `partial` threshold 0.9: revisit after real data (scrape jitter, OTel push intervals; XQ1).
- Whether `up{}` is worth an extra query per panel to refine `empty` reasons.
- Group-cloud visual design (separate brainstorm).
