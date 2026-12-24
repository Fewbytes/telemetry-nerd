# Reading and reporting `binding_verdict`

## Call

`binding_verdict(source, group="pgN" | kind + key | suggestion, range | start/end, step,
reference="auto", tz="UTC", matchers, error_matcher, alpha=0.05)`.

With `group`, the group's window, step and matchers are used and its roles get verdict badges and
a first-mover line in the UI. The window should be long enough to hold several steps per
detector block; the verdict is computed on the shown range, so choose the range to contain the
episode and some quiet time before it.

## References (what "changed" means)

| `reference` | reference windows | when |
|---|---|---|
| `previous` | the 4 windows just before | no daily rhythm, or a short incident window |
| `day` | the same window on 7 previous days | diurnal traffic |
| `week` | the same window on 4 previous weeks | weekly rhythm |
| `profile` | `day` or `week`, chosen by the cached operating profile | `operating_profile` on each role's expr (from the suggestion `detail` or the group) first; refused without a seasonal profile |
| `auto` | `profile` if cached, else `previous` | default; state which one was used |

`tz` sets the calendar for `day` / `week` shifts (local days, 23/25 h across DST). A profile
without seasonality makes `auto` fall back to `previous`. Fewer than 3 usable cycles gives `insufficient`. State `reference.label` and `chosen`. If `previous`
was used on a service with a daily cycle, say the comparison may flag the daily rhythm or hide a
change that matches it.

## Per-role fields

- `status`: `changed` | `no_change` | `insufficient` | `gap` | `error`. Only `changed` is a
  finding; `no_change` means no detected change at this power; the others are about the data.
- `conditions`: the applicability conditions the level test checked (principle 19), each
  `{condition, required, observed, met}`; `insufficient` names the failed one. `noise_floor`: the
  reference must show noise to judge a change by. A value role whose reference windows hold one
  constant value (a replica count at 3, a held gauge) is judged by the exact level model instead
  (`level.test` `exact_level`, `models`, evidence `<role>_exact_level_change`): now held at
  another value for >= 3 consecutive steps is `changed` with its size (`level_difference`; +0.001
  too: materiality is not its question). Its label rests on the cautious model (`models.cautious`:
  the level changes at random times, rarely enough that the reference saw none: `p_cautious` <= S
  / (e (B + R - 1))): a 60-step window after 4 x 60 reference steps gives ~0.09, so a replica
  count 3 -> 4 is "an exact change of +1, source undetermined" (not a mover); a 3-step window
  after a long constant reference is special cause. Now differing only by blips (< 3 steps) is
  `insufficient` (no `source`: no model applied); the same constant an exact `no_change`.
  `sample_and_hold`: the series interval is coarser than the step (runs counted in readings).
  A quantised value (an
  integer gauge with rare readings off its level) has no noise within the windows; its
  resolution q (the smallest step between the reference's values) is the floor instead: each
  window's level variance is at least q^2 / 12, so a change of one step over the window is
  within the resolution and is not flagged (a step of two or more may be). Counts meet it on
  their sampling variance (an all-zero reference: the exact test). Report an insufficient role
  as "not judged: <observed>", never as no change or undetermined. A reference with even one
  reading off its value is not exact: the noise model with the resolution's floor judges it.
- `direction`: higher / lower than the reference.
- `pattern`: `level` (window differs, no onset inside it), `shift` (one change point), `burst`
  (an episode that ended inside the window: blocks after it show the return), `blip` (a short
  episode that ended inside the window), `sustained` (still open at the window end; principle 9:
  not "it never recovered").
- `onset`: `at` plus `interval` and `basis` (an episode's CUSUM, or a change point with an interval
  from the data). The interval is the claim; `at` alone is not. `level` pattern has no onset.
- `level`: now vs reference with intervals. `threshold` (latency): the bucket edge, the
  reference share and the share now. `members` (utilization, saturation): judged per member; the
  role reports the worst. `near_bound` / `at_capacity` (utilization): runs near the natural
  bound. `model_check` (concurrency in a Little's law binding): the `check_littles_law` result — its
  `summary`, `discrepancy` (report it first), verdict, `classification` and `warnings`;
  `status: not_possible` when the binding has no concurrency signal.
- `source`: `special_cause` | `common_cause` | `undetermined` (spec §5.4). For error and
  latency shares and event rates the label rests on the cautious dispersion model: `models`
  gives the level test under the typical dispersion (reference median; independence when the
  reference saw no events) and the cautious one, an upper bound from the reference windows
  alone (the noisiest of >= 3 reference windows, or the reference's pooled dispersion at its 95%
  upper bound on the independent clusters it saw: a few events bound their clustering loosely;
  never the judged window's own), each with `p`, `flagged` and `assumes`;
  `label_rests_on: cautious`. When the reference cannot bound the dispersion (events in fewer
  than 2 reference windows, an all-zero reference, under one cluster) the cautious model does
  not apply (`dispersion_estimable` unmet, `models.cautious.applies` false): a change the
  typical model sees is `insufficient` (source undetermined, the typical model's direction,
  pattern and onset in `typical_change`). Report it as "not judged: the reference cannot bound
  the dispersion; under <typical assumes> p=...", never as a change, a special cause or
  undetermined (hint: more or longer reference windows that saw events). When the reference saw few or no events (<= 1 expected cluster
  a window), `level.test` is `exact_conditional` (now's events against the reference's given
  their exposures, assuming one rate in every window); between 1 and 5 a window it is
  `exact_t_blend` (the exact p blended with the t's, `t_weight` the t's share); then its ratio
  and interval are descriptive. `changed` with `undetermined` means only the typical model sees
  it: report "a change under <typical assumes> (p=...), not under <cautious assumes> (p=...)",
  never as a special cause.
- `evidence`: statistics for `finding_create`, citing the role dataset (`p_cautious` beside `p`).
- `caveats`: `overdispersed`, `heavy_tails`, `noisier_than_reference`, `recurring_step`,
  `skewed_counts` (clustered or sparse counts: the episode threshold was raised to what
  simulated in-control windows at the cautious dispersion need), input uncertainty flags.
- `recurring_step` (with that caveat): every reference window steps at the same phase (an hourly
  cron job, a batch): part of the reference's shape, not a change. Episodes are judged around each
  window's level before and after `at`; now's step (`now`, after minus before on `scale`) against
  the reference windows' steps (`reference`) with `p` and `flagged`. A flagged step alone is pattern
  `shift` with onset basis `recurring_step`: "the recurring step at 10:20Z was larger than in the
  reference windows", not a new change at 10:20Z.

## Ordering

`summary.moved` lists changed roles by onset, leaving out a change only the typical dispersion
model sees: that role is `summary.undetermined` (its `source` is undetermined), not a mover, and
must not be reported as one. `summary.insufficient` lists the roles whose model did not apply (a
failed condition, named in `summary.text`): undetermined means two applicable models disagree,
insufficient that no model applied. `summary.first` names one only when its onset
interval does not overlap the next one. Otherwise `summary.text` says simultaneous within a
stated margin. A role with pattern `level` has no onset and cannot be ordered: "first" means
first among roles with onsets, so a changed `level` role may have moved earlier. The family alpha
controls false flags, not ordering or onset claims, and onset intervals are approximate (Bai's
interval for a shift covering most of the window runs below its nominal 95%).

Wording: "Duration moved first (onset 10:00Z, interval 09:56-10:02Z); errors followed (10:20Z,
10:17-10:21Z): the intervals do not overlap." Or: "Utilization and saturation moved together
within +-2 min; no ordering is supported." Order of detection is not cause.

## What the roles measure

- **errors**: the error share (errors / requests) on effective sample size (overdispersion and
  autocorrelation reduce n), Wilson / binomial intervals. A burst of 10x on 0.2% is reported as a
  share, not as "5 more errors".
- **duration**: the share of requests above the bucket edge where the reference share above is
  nearest 5% (the reference's ~p95 edge; 1.2% in the worked example because buckets are coarse),
  from the histogram.
  A shift of the whole distribution shows as that share rising; a change entirely below the edge
  does not. When latency matters elsewhere, follow with `query_distribution` / `fraction_over` /
  `show(mark="histogram", windows=[...])` for the full distribution.
- **rate, concurrency, utilization, saturation**: the per-step value against the reference's
  spread. Rate drops matter as much as rises.
- **USE errors**: a rate of events, quasi-Poisson.

## Template for the answer

"Against <reference label> (<k> windows), at <alpha> family-wise over <m> signals: <role> <direction>
(<pattern>, onset <approximate interval> | no onset inside the window), <statistic with
interval and n, e.g. 1.2% [CI] of n=... to 6.1% [CI] of n=...>.
<ordering sentence>. <caveats>. Not tested: <gap / insufficient roles>." Then `finding_create`
with the evidence objects exactly as returned, and say when a flag such as `input_uncertainty`
makes the interval a lower bound.

## Do not

- Say "healthy" for `no_change`; say "no change detected against <reference>".
- Claim an order from overlapping intervals, or a cause from an order.
- Quote latency as a percentile or a mean here; quote the share above the stated edge.
- Treat `at_capacity` or `model_check` as test results.
- Call an `undetermined` change a special cause, or quote the typical model's p without the
  cautious one.
- Re-run with different `alpha`, references or ranges until something flags: the family budget is
  per call, and the range is chosen before seeing the verdict.
