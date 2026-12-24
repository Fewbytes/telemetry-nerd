# Binding verdicts: per-signal health with evidence (bead czt.4)

For a USE / RED / Little's law binding: did each golden signal move against a stated reference,
how (a level change, a burst, a sustained episode), when did it start (with an interval), and
which one moved first. Every number is evidence (`core.wire.statistic`), every test is counted
in one family-wise error budget, and nothing averages percentiles.

## API

MCP `binding_verdict(source, kind+key | group | suggestion, range | start/end, step,
reference="auto"|"previous"|"day"|"week"|"profile", tz, matchers, error_matcher, alpha=0.05)`
and `TelemetryService.binding_verdict(...)`. Roles are resolved and planned exactly as
`show_binding` does (`BindingOps.resolve` + `plan_role`, czt.3), fetched through the same
`_fetch` (error ratio = errors / requests per member and step; latency = the histogram).
With `group=pgN` the group's time range, step, matchers and error matcher are used and the group's
roles are annotated (`GroupRole.verdict`, `PanelGroup.verdict`): the UI shows a badge per role
and the first-mover line in the group header.

Returns `{binding, group?, range, step, reference, family, roles: {role: {status, direction,
pattern, method, level, episodes, onset, near_bound?, model_check?, evidence, caveats}},
summary: {moved, first, order, text}, caveats}`. `status`: `changed` | `no_change` |
`insufficient` | `gap` | `error`.

## Reference

k previous time ranges of the same length on the same step grid, each fetched like now (cached):
`previous` (4 adjacent time ranges before now), `day` (the same time range on 7 previous days), `week`
(4 previous weeks); shifts by `analysis.seasonal.cycle_shifts` (local calendar days in `tz`,
23/25 h across DST). `auto` / `profile`: the cached operating profile of the role expressions
picks `week` (hour_of_week) or `day` (hour_of_day), else (auto only) `previous`; `profile`
without a seasonal profile is refused with a hint (`operating_profile` first). The choice and
its basis are stated. Fewer than 3 usable cycles: `insufficient` (as compare_seasonal).

Uncertainty comes from the spread across the reference cycles (random effects, Student t with
k-1 df), never below each cycle's own sampling noise: one quiet hour is not "normal".
Principle 19's `noise_floor` (09qv.4; `conditions` / `insufficient` per role): a value whose
reference windows show no noise within them (a held or quantised gauge) takes their resolution q
(the smallest step between their values) as the floor, q^2 / 12 on each window's level (one
step's uniform variance, not averaged over the steps: a held level rounds the same way at every
step); a reference constant at one value is judged by the exact level model (`exact_level`, 09qv.4): a reference held at one value through >= 8 readings, then >= 3 consecutive judged readings at one other value is an exact level change of the stated size (no noise model). Typical model: the reference's value is the level (p = 0); cautious model: the level changes at random times, rarely enough that the reference saw none, p <= S / (e (B + R - 1)) for B reference readings, a run of R and S possible starts (a day or week gap before now counts when the run opens the window); the label rests on the cautious one (`typical_only`
when only the typical model holds it: undetermined, not a mover). Blips (< 3 steps):
`insufficient`; the same constant: an exact `no_change`. Counts meet the noise floor on their
sampling variance.

## Per-role methods (analysis/verdicts.py, pure)

Two detectors per role, each on now against the reference cycles:

1. **Level** (whole time range). A per-cycle level and its sampling variance; now against a
   Student-t prediction interval from the kept reference levels (atypical cycles excluded by
   `seasonal.atypical_levels`), s^2 = max(sample variance, mean sampling variance),
   var = s^2 (1 + 1/k) + max(0, V_now - mean V). p two-sided.
2. **Episode** (within the time range, so onsets can be timed). A standardised per-step residual
   relative to now's own robust level, two-sided tabular CUSUM (k = 0.5) run without restarts:
   an episode is an excursion that exceeds h. h is solved so that the in-control probability of
   any episode over the window's N blocks is at most the detector's alpha, from the Brook-Evans
   ARL (`spc.cusum_arl`, h <= 30) under a conservative scenario as in `analyze` (sigma at its
   one-sided 95% upper bound from the reference's points, now's median centre off by one
   standard error). Maximalist spread: when now's own robust spread (from successive
   differences, so a shift or an episode does not inflate it) is wider than the reference's,
   now's is used (`noisier_than_reference`: e.g. a share's variance at a higher share).
   Autocorrelation:
   when the reference residuals' lag-1 phi is significant the CUSUM runs on AR(1) residuals
   (as SPC). Heavy-tail guard: the same detector on every reference cycle; if any would fire, h
   is raised above its largest excursion (`heavy_tails`).

| role | per-step data | level | episode residual |
|---|---|---|---|
| RED errors (error ratio) | errors a_t, requests n_t = rate x step (summed over members) | logit of the time range's share on **effective n** = N / (phi tau): phi the Pearson dispersion of per-step counts (reference median, >= 1; and the cautious model below), tau the integrated autocorrelation of the Pearson residuals | Pearson (a - n p_c) / sqrt(phi n p_c (1 - p_c)), steps merged into blocks with >= 5 expected errors (h also simulated for skewed counts, below) |
| duration / latency (histogram) | requests above a threshold x and all requests, per step, from the histogram | as errors (the share above x) | as errors |
| rate / arrival_rate, concurrency, saturation, utilization | the per-step value (log scale when all > 0, else linear) | mean of the time range | (value - day/week phase shape - now's median) / within-cycle robust sigma of the reference |
| USE errors (a rate of events) | events a_t = rate x step | log rate, quasi-Poisson | Pearson for Poisson, blocks >= 5 expected (h also simulated for skewed counts) |

- **Two dispersion models for counts (principle 16, bead 8jjy).** Results are model outputs:
  the level test runs under the *typical* dispersion (the reference time ranges' median phi;
  independence when no reference time range saw an event) and the *cautious* one, an upper
  bound from the reference time ranges alone (09qv.11): the larger of the largest of >= 3
  reference phis (now may be as noisy as the noisiest normal time range) and the reference's
  pooled per-step phi x tau at its one-sided 95% upper bound, on k = min(df, events / phi)
  independent clusters (est x k / chi2_0.05(k), as analyze's clean spread). Until 09qv.11 the
  largest of 1-2 phis stood in, or with no reference events the judged time range's own phi
  (one draw of a dispersion that varies between ranges, inflated by the change and blind to an
  episode as long as the range: errors in hour-long episodes in 30% of the ranges were special
  in 8.5% of quiet seeds against the role's ~1.7%, now 0%). The cost is power where the
  reference saw few events: errors born in now (an all-zero reference) are insufficient data,
  no longer special (98% before); ~1 -> ~10 errors an hour special 82% -> 2% (the typical model
  still sees 88%); ~3 -> ~15 an hour 46% -> 28%. When the reference cannot bound it (events in < 2 reference time
  ranges or under 1 cluster: `dispersion_estimable`, principle 19) the cautious model does not
  apply: a change the typical model sees is `insufficient` data (source undetermined, the
  typical result as context), never labelled; no change needs no condition (both tests only
  lose power as the dispersion grows). The episode stage's simulated null runs at the cautious
  phi, so an episode holds under the cautious model only where it exists. A request sibling is not used: a share is binomial given the
  requests, so traffic burstiness is conditioned out. `changed` stays the detection; the role's `source` is
  special cause only when the change holds under the cautious model (the level flagged under
  it, or an episode), else `undetermined`, with both results in `models` and
  `label_rests_on: cautious`.
- **Skewed counts: a simulated episode threshold (beads 8jjy, t582).** Clustered or sparse
  counts leave skewed per-block residuals: now's median block sits below the mean, so the CUSUM
  around it drifts up, and the 4-7 reference peaks of the heavy-tail guard are too few to stop
  it (14.5% false alarms under negative-binomial errors). 8jjy merged steps into blocks of >= 5
  expected clusters (events / the cautious phi); phi also carries the rate's jitter, so phi
  ~1.2-2 on 6 errors a step already halved the blocks and raised h (12.3 -> 14.2: fewer points
  for the centre and sigma), a x3 burst of 8 minutes fell from 97% to 80%, and amid clustered
  errors the window held < 8 blocks (no episode test at all). Now blocks hold >= 5 expected
  events only, and when the counts are more skewed than Poisson at 5 events ((2 phi - 1) /
  sqrt(phi m) > 1 / sqrt(5), m the expected events a block, phi the cautious one) h is also the
  (1 - alpha) quantile of the largest excursion over simulated in-control windows: negative-
  binomial block counts at the reference rate on now's exposure, variance phi x mean (events in
  independent geometric clusters, or a gamma-mixed rate: the same skew for a given phi), each
  centred on its own median share and run through the stage's own transforms (recurring-step
  centring, prewhitening, the reference scale, now's own spread when wider, the sigma scenario);
  60 / the episode alpha windows (>= 30 beyond the quantile at half of it; 2000-20000, fixed seed), the order statistic with a 90% margin for the
  simulation's noise (`skewed_counts`). Its model: cluster sizes no heavier-tailed than
  geometric (Zipf sizes with exponent 2.2, infinite variance, flag 3% of error roles against the
  per-role 1.7%).
- **Sparse or no reference events (beads p9gx, dxy3).** The logit / log-t needs each time
  range's level near normal and its between-time-range spread estimable; with a few events in
  all it has neither (continuity-corrected zeros and ones, 3 df): it could not flag 100 errors
  after 4 empty time ranges (p ~0.04 at 0.8%), nor ~10 errors after ~1 a time range (2% of
  seeds). The level's p then comes from the exact conditional comparison of one rate across
  now and the reference time ranges, as analyze's departure test: given the A + B events (now's
  A, the reference's B), now's count is Bin(A + B, s), s now's share of the exposure (requests
  for a share, time for a rate); `binom_tail(A / D, B / D, s)` on clusters under the model's
  dispersion D (now at least one cluster when it saw any). One-sided (a rise) while the
  reference holds too few clusters for now's silence to be flagged (2 (1 - s)^(B / D) >= alpha:
  with B = 0, p = s^A); else two-sided, twice the nearer tail.
  **Switch rule**, on e = B / D / k, the reference's expected clusters per time range under
  each model (typical and cautious, each its own D): e <= 1 the exact test alone; e >= 5
  (MIN_EXPECTED, the normal approximation's floor, as the blocks) the t alone; between them
  p = p_exact^(1 - w) x max(p_exact, p_t)^w, w = log(e) / log(5). The blend is continuous in
  e (no p jumps as one more reference event arrives), never below p_exact (as valid as the
  exact test) and reaches the t's p at e = 5 unless the exact is the weaker of the two there
  (it then jumps down to the t's, the regular regime as before). Its extra assumption, where
  the exact test weighs in: one rate in every time range, since a few events cannot estimate
  the between-time-range variation the t carries (a rate varying with log-sd 0.5 between time
  ranges, ~3 errors an hour: 1.0% flagged on the errors role, below the per-role alpha); the
  power left between e = 1 and 5 is the t's (its 3 df). The effect and its interval stay the
  t's, descriptive; `level.test` says which (`exact_conditional`, `exact_t_blend` with
  `t_weight`, `student_t`).
- **Latency threshold** from the reference only (never from now): the bucket edge shared by
  all cycles whose pooled share above is nearest 5% (the reference's ~p95 edge) with >= 20
  expected above per cycle; exact at a bucket edge (fraction_over). The share above it is a
  binomial share per step; percentiles are never averaged. The shape distance (largest CDF
  difference, now vs the pooled reference) is reported, descriptive.
- **Members.** Additive roles (rates, error and latency counts, concurrency) are judged on the
  total over members. Utilization and saturation are judged per member (not additive; one hot
  member matters), Bonferroni across members inside the role's budget; the role reports the
  worst member.
- **Near bound** (utilization): runs of >= 3 steps at >= 90% of the natural bound (1, or 100
  for percent, from the data and the expression). Exact counts, a stated threshold rule, not a
  test: it qualifies a change (`at_capacity`) and does not spend alpha. A saturation metric whose
  name says throttling is noted as such. (A saturation `bounded_by` limit line is a follow-up.)
- **Concurrency (Little's law binding).** Judged as a value, plus `model_check`: the
  check_littles_law verdict over the same time range (czt.2; L vs lambda W with its own propagated
  interval and its own stated 5% FWER, reported, not counted in this family).

- **A recurring step (bead vyi2).** The CUSUM assumes no level step inside a time range, and
  its h is raised above every reference time range's largest excursion; when every time range
  steps at the same phase (an hourly cron job or batch, `previous` references), now's step
  outranks all k reference steps about 1 / (k + 1) of the time. So before the CUSUM the
  reference time ranges are scanned for a step at one common phase, its size free per time
  range: the sum of their squared standardised steps (long-run sigma from their residuals
  around the two levels, AR(1)) against chi-square(k), Bonferroni over the phases scanned, at
  the episode alpha. Found, it is the reference's shape: every time range, now included, is
  centred on its own level before and after that phase and the CUSUM runs at half the episode
  alpha; now's step (link-scale level after minus before; counts under the cautious
  dispersion) is judged against the reference steps as the level is (Student-t prediction
  interval, random effects) with the other half. The gate reads the reference only, so the
  split holds given it. Simulated (verdict_sim, 4 references): a step of random size at minute
  20 of every window flagged 10% of RED bindings before, 5.5% after; a fixed x1.3 step that
  grew to x1.6 was caught 18% before, 89% after; moved to minute 40, 1% before, 100% after.
  Day/week references already remove the phase shape and skip it.

**Pattern.** `level` (the time range differs, no onset inside it), `shift` (a single changepoint
inside the time range), `blip` (an episode of <= 2 blocks that ended), `burst` (an episode that
ended: >= 3 blocks follow its CUSUM peak), `sustained` (an episode still open at the end).

## Onsets and ordering

Onset = Page's estimator: the first step of the CUSUM excursion that fired (in the direction of
the level change when the level detector fired too). Interval = [onset - one block - the rate
window's lookback, the step at which it fired]: a change cannot be detected before it happens,
and rate() smears a change back by its window. When the level detector fired but no episode in
its direction exists (the change covers most of the time range), the single changepoint of the
CUSUM-of-deviations test (`stability.changepoints`) is used, with Bai's (1997) 95% interval
+- 11.03 (sigma_lr / delta)^2 steps; failing that, "before the time range". Only now's recurring
step differs (vyi2): `shift` at the step's phase (basis `recurring_step`).

Ordering is only claimed when intervals do not overlap: "errors moved first (onset 12:03Z,
11:58-12:05Z); duration followed (12:20Z)"; overlapping intervals read "simultaneous within
+-X" with X the half-width of their union. Never more precise than the intervals.

## Multiple comparisons

One family per call: FWER alpha (default 5%) over every judged role, Bonferroni:
alpha_role = alpha / m (m = roles with data), split equally between the level and the episode
detector (alpha / 2m each), and across members for per-member roles. Stated in `family`. A quiet
binding therefore raises no flag with probability >= 1 - alpha (calibration below).

## Evidence and uncertainty

Per role `evidence`: the level statistic (odds ratio of the share or ratio / difference of the
level vs the reference, with its 95% prediction interval), now's share with a Wilson interval
on effective n, and `onset_ms` with its interval for a changed role, citing the role's dataset
(error ratio: the ratio dataset; parameters name num / den). `core.uncertainty.mark_statistics`
runs over the datasets the statistics were computed from (num / den, histogram, value
datasets): clean source data leaves them unflagged; anything else flags them (spec §5.3).

## Validation (seeded, tests/unit/test_verdicts.py; `scripts/calibrate_verdicts.py`)

Synthetic RED and USE sets (1-min steps, 1 h time ranges, 4 previous time ranges; requests ~3000/step
with per-cycle level jitter and AR(1) noise; error share 0.2% with overdispersion; lognormal
latency in classic buckets with a jittered median; utilization ~0.4 AR(1)):

- quiet: no role flagged at the family alpha (numbers in the calibration table below);
- error burst (x10 for 8 min): errors `changed` (burst), onset interval covering the truth;
- latency shift (median x1.6 from minute 20) then an error burst at minute 40: duration first,
  errors second, ordering claimed;
- saturation episode (utilization -> 0.97 from minute 20 to 40, queue x5 from 22): utilization
  and saturation `changed`, utilization `at_capacity`, simultaneous (2 minutes apart, onset
  intervals overlap).

Service tests (`ScenarioSource`: values keyed by minute and member, so every reference time range
is reproducible) run the same scenarios end to end through `binding_verdict`, the group
annotation and the MCP tool.

Calibration (`uv run scripts/calibrate_verdicts.py`, 400 seeds each; flagged = `changed`,
special = holds under the cautious dispersion; clustered rows draw negative-binomial errors in
now and the reference):

| scenario | any role flagged | any role special | planted role(s) flagged | planted special | onset error (min) | onset interval covers | order right / wrong / simultaneous |
|---|---|---|---|---|---|---|---|
| quiet RED | 0.5% | 0.5% | - | - | - | - | - |
| quiet USE | 1.2% | 1.2% | - | - | - | - | - |
| quiet RED, clustered errors (NB, size ~5, log-sd 0.5) | 2.2% | 2.2% | - | - | - | - | - |
| quiet RED, rare clustered errors (~5/h, size ~10) | 13.8% | 1.5% | - | - | - | - | - |
| quiet RED, rare independent errors (~1/h) | 0.8% | 0.5% | - | - | - | - | - |
| error burst x10, min 30-37 | 100.0% | 100.0% | errors 100.0% | errors 100.0% | 0.0 | 100.0% | - |
| latency median x1.6 from min 20 | 100.0% | 100.0% | duration 100.0% | duration 100.0% | 0.0 | 96.5% | - |
| error burst x3, min 30-37 | 97.0% | 97.0% | errors 97.0% | errors 97.0% | 0.0 | 100.0% | - |
| latency median x1.2 from min 20 | 97.5% | 97.2% | duration 97.2% | duration 97.0% | 0.0 | 85.6% | - |
| request rate x0.6 from min 30 | 100.0% | 100.0% | rate 100.0% | rate 100.0% | 0.0 | 96.5% | - |
| latency x1.6 from 20, then errors x10 at 40-47 | 100.0% | 100.0% | duration 100.0%, errors 100.0% | duration 100.0%, errors 100.0% | 0.0 | 98.6% | 385 / 1 / 14 |
| error burst x3, min 30-37, clustered errors | 4.8% | 4.8% | errors 3.5% | errors 3.5% | 18.5 | 92.9% | - |
| saturation: util 0.97 min 20-40, queue x5 from 22 | 100.0% | 100.0% | utilization 100.0%, saturation 100.0% | utilization 100.0%, saturation 100.0% | 0.0 | 99.0% | 8 / 1 / 391 |
| errors born: ~10/h in now, none in the reference | 99.8% | 98.2% | errors 99.8% | errors 98.0% | - | - | - |
| errors born: ~30/h in now, none in the reference | 100.0% | 100.0% | errors 100.0% | errors 100.0% | - | - | - |
| errors born: ~30/h in clusters of ~10 in now, none in the reference | 89.8% | 28.2% | errors 89.5% | errors 27.0% | - | - | - |
| quiet RED, sparse errors (~3/h) | 0.8% | 0.8% | errors 0.2% | errors 0.2% | - | - | - |
| quiet RED, sparse clustered errors (~3/h, size ~3) | 7.2% | 0.5% | errors 7.0% | errors 0.5% | - | - | - |
| quiet RED, sparse errors (~3/h) varying between windows (log-sd 0.5) | 1.5% | 0.8% | errors 1.0% | errors 0.2% | - | - | - |
| quiet RED, rare independent errors (~1/h), errors role | 0.8% | 0.5% | errors 0.2% | errors 0.0% | - | - | - |
| errors x10 on a sparse reference: ~1/h -> ~10/h | 87.8% | 81.8% | errors 87.8% | errors 81.8% | - | - | - |
| errors x5 on a sparse reference: ~1/h -> ~5/h | 35.0% | 28.0% | errors 34.5% | errors 27.5% | - | - | - |
| errors x5 on a sparse reference: ~3/h -> ~15/h | 48.0% | 46.8% | errors 47.5% | errors 46.2% | - | - | - |
| errors x3 on a sparse reference: ~3/h -> ~9/h | 14.8% | 13.8% | errors 14.2% | errors 13.2% | - | - | - |

Before the cautious blocks (8jjy): clustered errors (size ~5) 14.5% false alarms, rare clustered
errors 1.5%; error burst x3 97.0%; x3 burst amid clustered errors 24.5% (on a detector that
false-alarmed 14.5%). With the cautious blocks (8jjy, before t582): clustered errors 1.5%, x3
burst 80.0% (phi ~1.2-2 from the share's rate jitter already asked for 2-step blocks), x3 burst
amid clustered errors 0% (< 8 blocks: only the level test ran; 1.2% any role). With per-step
blocks and the simulated h (t582): clustered errors 2.2% (any role; the errors role alone 0.8%
on other seeds), x3 burst 97.0%, amid clustered errors 3.5% (x10 amid clustered errors ~1.5% ->
34%); other nulls (clusters of ~20, cluster-size log-sd 1, clusters of 2, a 2% share in
clusters of 5, a 0.05% share in clusters of 3) 0-1.0% on the errors role. Clustered-event power is what the data allows
under the cautious model, not a tuned number.

Before the exact test after an all-zero reference (p9gx): errors born in now (4 empty
reference time ranges) ~10/h 0.0% flagged, ~30/h 0.0%, ~30/h in clusters of ~10 0.0%; rare
clustered errors 1.5% flagged. Now the typical model (independence) flags rare clustered errors
6.8% (labelled undetermined; 1.5% special, unchanged): the clusters it does not model.

Before the exact test on a sparse reference (dxy3; the sparse rows' nulls give the errors role
in the planted column): ~1/h -> ~10/h 2.0% flagged (2.0% special), ~1/h -> ~5/h 1.8% (1.5%),
~3/h -> ~15/h 0.0%, ~3/h -> ~9/h 0.0%. Nulls, errors role: ~1/h 0.0%, ~3/h 0.0%, ~3/h varying
between time ranges 0.0%, ~3/h in clusters of ~3 0.8% flagged (0.2% special); rare clustered
errors (~5/h, size ~10, any role) 6.8% flagged (1.5% special). Now the typical model
(independence: the reference has too few events for its blocks' phi) flags clustered sparse
errors more often (7.0%, 13.8% any role; labelled undetermined, special 0.5%, 1.5%): again the
clusters it does not model.

Quiet, 2000 seeds: any role flagged 2.0% (RED) / 1.8% (USE) at the nominal family-wise 5%
(conservative; per role 0.3-1.1%). Onset intervals cover the truth 90-100% (Bai's interval
for a shift covering most of the time range runs slightly below its nominal 95%). Power is what k
reference time ranges allow at alpha / 2m: a 20% latency median shift is caught ~98% of the time,
a 3x error burst of 8 minutes ~97% (80% with the 8jjy cluster blocks); the episode detector carries most of it (the level
detector's t with k-1 = 3 df at 0.8% is strict).
