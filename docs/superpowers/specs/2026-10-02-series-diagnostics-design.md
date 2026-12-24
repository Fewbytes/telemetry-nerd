# Series diagnostics: `analyze` (bead lkn.1)

One call that runs the right checks on a time series and returns a compact, evidence-ready
report plus an SPC panel. Downstream: seasonal comparison (lkn.2) reuses the autocorrelation /
ESS / harmonic-fit / control-limit blocks; fleet analysis (lkn.3) reuses robust centre/scale,
run rules and EWMA/CUSUM on per-series deviations.

## Principles (carried over)

Principles 4, 8, 10, 11 and 14 apply (`docs/principles.md`). Consequences for this op:

- Preconditions as for `spectrum`: percentile series, distributions and raw counters are refused
  with hints (`time_op_problem`; principle 10); gaps are not interpolated (principle 11): autocorrelation uses only pairs
  of observed points `k` steps apart, run rules break at gaps.
- Every statistic carries an interval or a stated n (exact counts). Intervals use the
  **effective sample size** (n_eff = n / τ_int), never the raw n.
- SPC limits come from a **stated baseline time range**, never from the data being judged
  (principle 14). Default
  baseline: the first half of the dataset range; the judged time range is everything outside it.
- Verdict says `insufficient_data` instead of guessing.
- No scipy: numpy + `statistics.NormalDist` + small closed forms (documented below).

## Modules (pure, no I/O)

| module | content | reused by |
|---|---|---|
| `analysis/autocorr.py` | gap-aware ACF, τ_int (Geyer initial positive sequence), n_eff, AR(1) fit and residuals | lkn.2, lkn.3 |
| `analysis/stability.py` | harmonic (seasonal) fit, trend with AR-adjusted interval, CUSUM changepoints (binary segmentation), KPSS, variance ratio, distribution shape | lkn.2 |
| `analysis/spc.py` | robust baseline limits with intervals, run rules, EWMA, CUSUM, in-control ARL by Markov chain, expected false alarms | lkn.3 |
| `analysis/diagnostics.py` | composes the above per series; verdict + reasons + evidence | service |
| `core/signal_ops.py` | `analyze_summary` (MCP) and `spc_panel` (UI payload), memoised | |

## Checks

1. **Frequency.** `spectrum()` (Lomb-Scargle, Baluev FAP) gives white-noise-significant
   candidates. The white-noise FAP calls AR(1) wandering and the 1/f² power of a step
   "significant", so candidates are **confirmed against an AR(1) red-noise background**
   (φ from the residual after removing all candidates; z = p N / (2 S_AR(f)) ~ Exp(1);
   FAP = 1 − (1 − e^−z)^M, M = N/2), with prewhitening (stronger confirmed periods removed
   first) so sidelobes of one sinusoid are not extra periods. Order: structure on the raw series
   → periods confirmed on what it leaves → harmonics (≤ 3) removed → structure again.
   The standalone `spectrum` tool uses the same test (lkn.4): every peak gets `fap_red_noise`
   (on what the BIC structure model leaves), `significant` needs it < 1%, and the panel draws
   the per-series red-noise 1% level 2 S_AR(f) z*/N (dotted) beside the white-noise level.
2. **Autocorrelation.** ACF from observed pairs; τ_int = 1 + 2 Σ ρ_k by Geyer's initial positive
   sequence (lags ≤ n/4); n_eff = n / max(τ, 1) (never more than n). Lag-1 ρ reported with ±2/√n.
3. **Trend.** OLS slope on the de-seasonalised series; SE inflated by √τ of the OLS residuals;
   99% interval with Student-t (Cornish-Fisher expansion, df = n_eff − 2). Reported per hour and
   as change over the range.
4. **Level shifts.** CUSUM of deviations from the mean, statistic sup|S_k| / (σ_lr √n) against the
   Kolmogorov distribution (sup of a Brownian bridge). σ_lr = σ_e / (1 − φ) from an AR(1) fit to
   the residuals of the split model (so the shift itself does not inflate it). Binary
   segmentation, ≤ 3 changepoints, segments ≥ 8 points, α = 0.01 per test. Each shift: size with
   interval (σ_lr √(1/n₁ + 1/n₂)), time, p.
   **Held levels (09qv.8, principle 19).** Condition `noise_within_segments`: at least one
   segment shows noise around its level (robust σ > 0). When every segment sits exactly at its
   level at most readings (a held or quantised gauge; exact steps always), σ_lr would come from a
   few flickers and a value wandering below its resolution reads as rare clean shifts (rounded
   AR(1): 15-47% flagged at n = 120 and 480, now <= 2%). Those shifts are judged by the **held-level model**, the
   exact level model's two models (`analysis/exact_level.py`): typical, the held value is the
   level (p = 0, or the CUSUM p); cautious, the level changes at random times, and a change after
   B held readings, held ≥ R = 8 more, at one of S possible readings (the judged points when the
   shift lies in them, else the whole range) has P ≤ S / (e (B + R − 1)) at any rate of change,
   Bonferroni over the shifts. The label rests on it (`label_rests_on: held_level`): special
   cause below 0.01, else `undetermined` with a longer-constant-baseline hint (30 then 30:
   p ≤ 0.23; 600 then 20 judged: 0.008).
   **Sample-and-hold (09qv.8).** Readings, not steps: the series interval (source metadata) or a
   refresh period seen in the data (≥ 8 value changes, all on one lattice of k ≥ 2 steps:
   `stability.hold_lattice`; P ≤ ~0.9% by chance) sets the steps per reading. Exact steps need ≥ 8
   readings per segment (condition `refresh_finer_than_segments`); B and S count readings; the
   trend's and the variance ratio's τ is at least the steps per reading; the control chart judges
   one point per reading (condition `one_reading_per_step`; a gauge refreshed every 10 steps read
   99% of no-change charts special cause); the excursion test needs ≥ 8 baseline readings
   (`baseline_readings`: also a continuous-valued baseline whose only repeats are consecutive,
   each run one reading). Caveat `sample_and_hold`. With fewer than 8 changes a hold cannot be told
   from the data (an exact step series is indistinguishable from a held gauge): the source's
   series interval is the only check, and the held-level bound covers the rest.
5. **Stationarity.** KPSS (level) on the de-seasonalised series, Newey-West long-run variance with
   l = ⌊12 (n/100)^¼⌋; critical values 0.347 / 0.463 / 0.574 / 0.739 (10/5/2.5/1%). Reported;
   used as supporting evidence only (KPSS over-rejects under strong AR(1)).
6. **Heteroscedasticity.** Robust scale (MAD) of model residuals, last third / first third, with
   a log-normal interval from var(log σ̂_MAD) ≈ 1.36 / n_eff per third.
7. **Shape** of per-step values: skewness and excess kurtosis with moving-block bootstrap
   intervals (blocks ≈ 2τ; the normal-theory √(6/n) is far too narrow for skewed data); zero
   share (exact count + Wilson on n_eff); bimodality coefficient > 5/9 **and** negative excess
   kurtosis (BC alone fires on any strongly skewed law); `bimodal_from_shift` caveat.

## SPC

- **Baseline model.** Optional seasonal component (harmonics of significant periods, fitted on the
  baseline only, only if the baseline spans ≥ 2 cycles). Centre = baseline median (+ seasonal
  curve); σ = 1.4826 · MAD of baseline deviations: the **marginal** σ, robust to baseline outliers.
  Intervals: centre ± z · 1.2533 σ / √n_eff; σ · exp(± z √(1.36 / n_eff)); limits inherit both.
- **Autocorrelation.** Conventional individuals charts estimate σ from the moving range, which
  under positive autocorrelation underestimates the marginal σ and floods the chart with false
  alarms. Here (a) the drawn limits are centre ± 3 marginal σ ("widened" relative to MR), so the
  per-point false-alarm rate stays 0.27% under any stationary dependence; (b) when the baseline
  lag-1 φ is significant (|φ| > 2/√n), the sequence detectors (run rules, EWMA, CUSUM) run on
  AR(1) residuals e_t = d_t − φ d_{t−1} (only where t−1 was observed), standardised by their own
  baseline MAD. Near φ ≈ 1 the residual chart has low power for sustained shifts (≈ (1−φ)δ):
  caveat `near_random_walk`.
- **Rules** (counted over judged points, windows ending at the point, broken by gaps):
  1. beyond 3σ (raw series, marginal σ): rate 0.0027;
  2. 2 of 3 beyond 2σ, same side: 2(3p²(1−p) + p³), p = P(Z > 2);
  3. 4 of 5 beyond 1σ, same side: 2(5q⁴(1−q) + q⁵), q = P(Z > 1);
  4. 8 in a row on one side: 2 · 2⁻⁸.
  Each: count, expected count under control, Wilson interval on the rate.
- **EWMA** λ = 0.2, L = 3 (asymptotic limits) and **two-sided CUSUM** k = 0.5, h = 5 on the
  standardised sequence; statistics restart after each signal, so signals are episodes. In-control
  ARL₀ by Brook-Evans Markov chains (EWMA: Lucas-Saccucci, 2·100+1 states; CUSUM: 200 states,
  two-sided 1/ARL = 1/ARL⁺ + 1/ARL⁻). Expected episodes = n_judged / ARL₀; p = Poisson tail.
- **The marginal (09qv.7, principle 19).** Condition `marginal_near_normal` on the baseline's
  standardised sequence (what the deciding detectors see): its counts beyond 2, 3 and 4 σ not
  above the normal's (binomial, p ≥ 0.01 Bonferroni over the three) and its resolution (the
  smallest gap between its values) ≤ 0.5 σ (a coarser lattice puts the MAD on it: Poisson(3)
  σ_MAD 1.48 for a true sd 1.73). When it fails the deciding detectors are distribution-free
  (`marginal: baseline_ranks`, `marginal_method`): `beyond_baseline_range` replaces rule 1 (judged
  points above the baseline's maximum or below its minimum; P(k above) = C(n_j, k) / C(n_b + n_j,
  k) for exchangeable points, ×2 sides; ties count against the judged points), and the EWMA and
  CUSUM run on each point's normal score in the baseline's empirical distribution (mid-ranks;
  their normal ARL is conservative: the scores' tails are bounded). Rule 1 stays as a
  supplementary rule (no p). Master's chart read special cause on no-change series (n 120 /
  480): t3 9% / 83%, lognormal(1) 47% / 100%; now ≤ 1% (`tests/unit/marginal_sim.py`, 400 seeds).
  The condition fails on ~10% of normal baselines (σ is estimated): the cost is power there.
- **In control** iff none of the deciding detectors (rule 1 on the standardised sequence, or
  `beyond_baseline_range`, EWMA, CUSUM) exceeds its expectation at p < 0.01/3. p-values use a conservative scenario for the
  baseline's estimation error (σ at its one-sided 95% upper bound, centre off by its 95% bound)
  so a short baseline does not manufacture alarms. Rules 2–4 count overlapping windows: reported
  with expected counts, no p-value. The drawn-band exceedances (raw, marginal σ) are reported
  with a Wilson interval on n_eff (they cluster under autocorrelation).
- Minimum baseline: 30 points and n_eff ≥ 10, else the SPC section is `insufficient_data`.

## Reference baselines, seasonal residual charts, gaps (lkn.5)

- **`baseline="previous" | "day" | "week"`** (`baseline_cycles` 1..4 / 1..7 / 1..4): the limits
  come from a **separate fetch** of earlier time ranges (same expr, step, source, through the cache),
  aligned exactly as `compare_seasonal` does (`analysis/seasonal.cycle_shifts`: `previous` = the
  preceding time ranges of the same length, `day` / `week` = the same time range on previous local
  calendar days / weeks in `tz`, 23 h / 25 h across DST). Every point of the dataset is judged.
  The reference is prepended to the series for the chart (positions on the common step grid, so
  pairs, AR(1) residuals and run windows never span the gap between them) and the chart is then
  cut back to the dataset (`ControlChart.tail`). Output states the windows and their datasets;
  `show(mark="spc")` after such an `analyze` uses that reference (stored on the layer as `spc`).
- **Seasonal centre from the operating profile** (2as.7). A baseline that holds fewer than 2
  cycles cannot fit a daily / weekly cycle; then, if the cached operating profile of the
  expression is seasonal (`hour_of_day` / `hour_of_week`), the centre is
  `level + shape(t)`: the profile's per-bucket medians at their hour midpoints, joined linearly
  around the cycle (sparse buckets bridged), minus their median. Level and σ still come from
  the baseline only (median / MAD of y − shape), so the chart is a seasonal residual chart.
  "Holds 2 cycles" uses the time the baseline actually observed (several 6 h same-phase windows
  span days but observe hours). **The shape never sees the judged data**: the profile's seasonal
  model is re-fitted (`seasonal_profile`, model re-chosen) from its hourly history in the series
  cache with every hour that overlaps the dataset removed (`ProfileService.seasonal_excluding`,
  sync, never fetches; reported as `judged_hours_excluded`). Without a cached profile nothing
  changes (`seasonal_not_in_baseline` as before). Dataset harmonics (short periods the baseline
  holds twice) are fitted on y − shape on top; dropped periods the profile's cycle or one of its
  harmonics (≥ 2 h) explains no longer raise `seasonal_not_in_baseline`. The shape's own error
  (bucket medians of ~30 hourly values) is not in the centre interval; it is small next to σ
  for hourly-or-finer data (≈ 1.25 σ_hour / √30).
- **Gaps in the sequence detectors.** Across g missing steps (a gap, or a baseline stretch
  between judged parts) the EWMA decays by (1 − λ)^g, the time-aware EWMA with missing points
  given zero weight, and each CUSUM side drains by g·k, its in-control drift per step; nothing is
  imputed. No gap = the classic recursion, a long gap (≈ 20 steps for the EWMA, h/k = 10 for the
  CUSUM) = a restart. Both only shrink the statistic, so the in-control ARL can only grow
  (conservative); expected episodes stay n_judged / ARL₀.
- **Calibration** (seeded, in `tests/unit/test_spc.py`): 10% of judged points missing in runs of
  1–30: EWMA ARL ≈ 537 / 490 (white / AR(1) 0.7; theory 558), CUSUM ≈ 469 / 423 (465), run-rule
  rates 0.96–1.07× theory, 0/150 decided out of control. 6 h of 1-min data on a daily cycle
  (amplitude 3σ) against the preceding 6 h or the same 6 h last week, shape from 30 noisy days:
  rule-1 rate 1.25–1.3× nominal (limits estimated from 360 points), run rules 1.05–1.2×, EWMA /
  CUSUM ARL ≈ 450 / 350, 0% decided out of control; the flat centre is unusable there (baseline
  n_eff < 10 in most seeds, ~40% of points outside the band in the rest).

## Verdict (per series)

Primary label, in priority order, with every other label that applies in `also`:

| label | rule |
|---|---|
| `insufficient_data` | < 16 points (two changepoint segments), > 50% gaps, constant, or n_eff < 10 (unless an event count departs from an all-zero or mostly-zero baseline, below); 16-31 points are judged without a period search (caveat `no_period_search`: the spectrum needs 32) |
| `insufficient_data` (also) | n_eff < 10 after removing structure (near-unit-root series) |
| `level_shifted` | significant changepoint(s) (p < 0.01), \|δ\| ≥ 0.25 σ_within, step model has the lowest BIC; shifts between segments held at their levels (exact steps, or `noise_within_segments` failed) only when the held-level bound is < 0.01 (09qv.8), else `undetermined` |
| `level_shifted` (departure) | an event count (rate/increase of a counter) whose stated baseline (≥ 8 points) saw no events, or events at under half its steps (median and MAD 0: no control limits, bead rfv): exact conditional two-Poisson-rate test, p = P(Bin(A + B, n_judged/n) ≥ A) < 0.01 for A judged and B baseline events (= (n_judged/n)^A when B = 0) under the clustered model (A/D, B/D clusters, D = max(1, baseline, a clean spread or else the judged steps', sibling dispersion); the clean spread (mfox, n5i0) comes from the series' own earlier history at the same step (analyze fetches 24 ranges / 720-4032 steps before the range; its steps and events join the baseline) or the operating profile's events per hour (the judged hours excluded): max(long-run D, variance-to-mean of sums over judged-window-long windows) at its one-sided 95% upper bound on events / D clusters; `dispersion_source` names it; the history is used only when it reads as the range baseline's rate (hczp: the range's baseline and the last 1/8, 1/4, 1/2 of the joined baseline against the rest, two-sided on clusters, Bonferroni; failed, `departure.history.used` false with `not_used`); the range's own baseline gives a clean spread too when no history joins it; with a long baseline and no spread, the judged steps' D; with no clean spread and a short baseline the model does not apply, below) (`stability.departure`, evidence `departure_from_zero` / `departure_from_sparse_baseline`; bead 7thi) |
| `insufficient_data` (departure) | principle 19 (emxw, gfs3): when the Poisson model sees a rise (p < 0.01; otherwise common cause under any D, nothing to check) the clustered model applies only if (1) `history_one_rate`: a fetched history passes its self-check (failed: the rate moved before the range; neither history nor profile spread is used); (2) `spread_or_long_baseline`: a clean spread (history, the range's own baseline, the profile) or ≥ 360 baseline steps (HISTORY_THIN_STEPS; the judged steps' own D under-states an episode as long as the judged window, only a long baseline shows its rarity); (3) `departs_from_range_baseline` (history joined, p_clustered < 0.01): the clustered test at the same D against the range's own baseline alone is significant too (the self-check's shortest split is the range's baseline, a few events: a rate that rose at the range's start passes it, and the quieter history made the unchanged range a departure, 4-14% false alarms for x2-x15 rises; with it 0-0.2%); with no clean spread (D the judged steps' own) it applies only on ≥ 360 range baseline steps (1qnq: an error process in episodes, born at the range's start after an all-zero history, read 0.4-1.8% special without it). `history_absent_as_zero` (listed, met by construction, 1qnq): a counter born on its first event that is absent before the range reads as 0 events in its history where its live sibling reports (born_counters), so a counter born in the range has a history of zeros (`departure.history.absent_as_zero` steps), never a missing one; a history present at a constant 0 is used, not skipped. A failed condition: `departure.status` `insufficient_data` (its variation `source` undetermined), `p_clustered` null, `departure.conditions` lists each checked condition {condition, required, observed, met}, `departure.insufficient` the failed one, `longer_baseline` the earlier start to analyze over; no fallback estimate. The series verdict is `insufficient_data` unless another test found a change |
| `level_shifted` / `transient` (excursion) | no control chart judges the judged points (baseline < 30 points or n_eff < 10) or n_eff < 10: the contiguous run of judged points whose mean departs most from the baseline median is significant under the cautious model (`stability.excursion`, evidence `excursion`, bead 7f15; below). `transient` when the last judged point is back inside the cautious 3σ envelope, else `level_shifted` (still away at the end) |
| `undetermined` | the judged points were tested against the baseline (excursion, or a departure from a zero or mostly-zero baseline) and only the optimistic model calls it a change (both applicable): both p values in the reasons, never `stable`, never `insufficient_data` |
| `drifting` | 99% slope interval excludes 0, change ≥ 0.25 σ_resid, trend model has the lowest BIC |
| `periodic` | ≥ 1 period confirmed against red noise |
| `noisy` | none of the above, but heteroscedastic, heavy-tailed (kurtosis interval > 1) or SPC out of control |
| `new_events` | 1qnq: an event count whose series is absent from every step of its fetched history while its live sibling (same instrument and identity labels, another outcome) reports there (a counter born in the range: 0 events, `history_absent_as_zero`), then judged events: the judged steps' A events against B in the history of zeros joined with the range's own baseline, the departure's exact conditional test (Poisson; clustered on A/D, B/D, D = max(1, range baseline, judged, sibling)) with clustered p < 0.01, and its conditions: `history_absent_as_zero` (absent from all history steps, sibling at each: absent with no sibling is unknown, never new), `sibling_through_history` (the sibling at ≥ 50% of the history window's steps), `enough_history` (≥ 74 history steps per judged step and ≥ 360: a rare episodic process all along, absent by chance, is flagged ≤ (J + L)/(eH) ≤ 2J/(eH) ≤ 1% for episodes shorter than the judged window). Claims the events began after the history window, at or before the first event in the range (`stability.new_events.first_event`); it does not date the onset within the range, so it is separate from the departure (which stays insufficient on a short range baseline, `departs_from_range_baseline`); not added when the departure is special cause (that dates it) |
| `insufficient_data` (no judging model) | 09qv.3, principle 19: no model judged the judged points (`conditions`: `judged_by_a_model` false: the control chart, the excursion test, the departure test (an event count with no judged event after a zero baseline counts: p = 1), the changepoint test (judged points in the series, ≥ 8 of them: a shift at their start is one it can place; never against a separate reference) exact constancy (judged points equal to a constant baseline) and the exact level model (09qv.29: a constant baseline of >= 8 points, then >= 3 consecutive judged points at one other value: `level_shifted` held to the end, `transient` if it returned, when its cautious bound S / (e (B + R - 1)) < 0.01, e.g. 40 baseline then 3 judged points; else `undetermined`; `sample_and_hold` when the series interval is coarser than the step) all declined, e.g. 3 judged points after a constant baseline at a non-zero level; `baseline_calm` false rules out the chart and the excursion test: the excursion test's cautious model finds an excursion inside the baseline that moves its median ≥ 0.25 σ or its MAD σ ≥ ×1.5 relative to the rest; a short spike median and MAD resist, or one only the baseline model sees, is the caveat `baseline_not_calm` only) and no other test found a change. `baseline_calm` met null when untestable (< 16 baseline points or no spread): listed, not a failure |
| `stable` | none of the above, with a judging model that applied |

**Excursion** (bead 7f15, `analysis/excursion.py`). A short series (round 5's shipping: 24
points at 2 m, ~1 ms → ~260 ms for four steps) has too few baseline points for control limits,
and an episode that departs and returns fits neither the step nor the trend model: its rise
and fall stay in the residuals, so τ estimated on them is the episode itself and the n_eff gate
said `insufficient_data`. The excursion test estimates the common-cause variation where the
episode is not. Scan: every contiguous run of judged samples, mean minus the baseline median,
variance σ² min(L, τ)/L + (π/2) σ² τ / n_b, σ at its one-sided 95% upper bound from the
baseline's n_eff (1.4826 MAD, var(log σ) = 1.3605 / n_eff), Bonferroni over n_j(n_j+1)/2
runs. Two models (principle 16): **baseline** (σ, τ of the baseline deviations, normal noise)
and **cautious** (τ = max(baseline, the whole series' residuals after fitting the run), σ =
max(baseline, robust σ of every residual outside the run), Student-t4 tails); the label rests
on the cautious one: special cause when p < 0.01, undetermined when only the baseline model's
is, else common cause. When it is special cause and n_eff < 10, the structure is `excursion`:
τ, n_eff and σ_within are re-estimated from the residuals with the run fitted. Calibration
(`scripts/calibrate_excursion.py`, `tests/unit/test_excursion.py`; 24 / 31 / 60 points, half
baseline, 4000 trials): cautious false alarms ≤ 0.12% for white, AR(1) 0.5 / 0.8, a 2-step
query window, t3 and lognormal(0.5) noise, 0.88-1.0% for lognormal(1) (per-point skew 6, the
binding case); the baseline model: 0.7-4.8% for Gaussian noise at 24-31 points, 10-20% under
t3, 32-62% for lognormal(1). Power for a 4-step episode in 24 points (cautious): 20σ 60%
(white) / 23% (query window) / 28% (AR 0.5), 30σ 90% / 61% / 60%, 100σ ≥ 99%; one isolated
point needs ≳ 30σ (a 15σ spike is `undetermined`). The price of holding under heavy tails and
skew on a 12-point baseline: a 10σ episode is mostly `undetermined`.

**Ratios over a born counter** (bead wr6j). `sum(rate(err[w])) / sum(rate(calls[w]))` with
`err` an outcome child born on its first event: PromQL's division drops every step where the
error series does not exist yet, so the ratio is born at the fault like its counter (7thi).
analyze fetches the numerator and denominator (same grid) and computes the ratio at each step
where the denominator > 0, the numerator read as 0 outside its observed lifetime there
(`born_counters.fill_ratio`; interior gaps stay gaps; caveat `absent_as_zero`, `ratio` in the
output). The departure from a zero baseline is then tested on the numerator's events with the
denominator as exposure (its judged share replaces n_judged / n) and as the sibling dispersion
source. Without the parts (fetch failed, coarsened, another shape), skipped series carry the
exact rewrite `(A or B * 0) / (B)`.

Materiality (0.25 σ; "small" below 1 σ) is a stated parameter: smaller significant shifts and
trends are reported as `minor`; an out-of-control chart explained by a (minor) shift or trend is
not "noisy". Reasons are short strings with the numbers.

## API

- MCP `analyze(dataset, baseline_start?, baseline_end?)` → `{dataset, effective_step, baseline,
  series: [{labels, verdict, also, reasons, n, n_eff, frequency, stability, spc, shape}], skipped,
  caveats, draw}`. Key numbers carry `evidence` statistics (dominant_period, trend_slope,
  level_shift, spc_centre_line, spc_sigma, beyond_3sigma_rate); counts are exact.
- `show(dataset, question, mark="spc", windows=[{start, end, label: "baseline"}])`: the window is
  the baseline (default first half, same function as analyze).
- Panel payload `kind: "spc"`: per series ts, value, centre, lcl/ucl (+ 2σ), violations
  `{ts, value, rules}`, EWMA/CUSUM signal times, baseline time range, mode, caveats.
- UI `SpcPlot.svelte`: series line (null rows at gaps), centre line, 3σ band, shaded baseline
  window, violations (filled: deciding rules, hollow: supplementary run rules), legend stating
  baseline, mode (individuals | AR(1) residuals), n, n_eff.
  lkn.6: the payload carries `level`, `centre_interval`, `sigma_interval` (99%, from the
  baseline's n_eff) and `seasonal`; the panel draws darker strips for the centre interval and
  each limit's interval (level and σ intervals combined: upper limit
  [c + Δlo + 3σlo, c + Δhi + 3σhi], lower [c + Δlo − 3σhi, c + Δhi − 3σlo]). Hovering a
  flagged point shows its time, value and every rule it broke with what the rule means; a
  checkbox hides the supplementary run rules (2 of 3, 4 of 5, 8 in a row). A reference baseline
  is not shaded (not in range); the legend names it and says every point is judged.
  i9wz, count chart: an event-count series whose baseline is all or mostly zero (MAD σ 0: no
  3σ band) and that analyze judges by `stability.departure` gets `mode: "counts"` instead of
  `insufficient_data` (`analysis/count_chart.py`). `counts` carries events per step (value ×
  events per step; a ratio's numerator events), the events the baseline rate expects per step
  (∝ the step's traffic for a ratio's numerator) and, per judged step k only, an exact upper
  limit under each of the departure's two models: the largest count a with
  P(Bin(a + B, s_k) ≥ a) ≥ α/n_judged (Poisson), and the same on max(1, a/D) and B/D clusters
  (clustered, D the departure's own dispersion, not re-estimated); s_k the step's share of
  (baseline + step) exposure, B the baseline's events (rounded up). Bonferroni over the judged
  steps: under each model's null P(any judged step flagged) ≤ 1% (measured, -m calibration:
  clustered 0–0.01%, Poisson-under-Poisson 0.1–0.5%). Violations: `above_clustered_limit`
  (special cause, deciding, filled) and `above_poisson_limit` (undetermined, hollow); the
  caption names both models, D and its source, and the departure's two p values over all judged
  steps (the label rests on that pooled test: a sustained rise can be special cause with no
  single step over its limit, and one burst of clustered events, ~one cluster under the judged
  D, is only undetermined per step as in the label).

## Validation

Seeded simulations in tests: white noise and AR(1) φ = 0.7 — rule-1 rate within the binomial
interval of 0.0027; run-rule rates within the theoretical per-window rates; EWMA/CUSUM episode
counts consistent with Markov-chain ARL₀; and the MR-based σ baseline (conventional) shown to
over-alarm under AR(1). Synthetic period / step / drift / white / AR(1) / short series get the
right verdict.
