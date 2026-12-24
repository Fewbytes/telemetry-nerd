# Applicability conditions audit (09qv.1)

Part 1 of epic `telemetry-nerd-09qv` (principle 19: a model runs only where it applies). For
each model op: its applicability conditions, which it checks today (file:line, threshold), what
it does when one fails, and whether the result lists the conditions. Line numbers are at master
`4063bc2`. Read-only audit: no code changed.

## Summary

- **Only one model follows principle 19 today.** The departure test (`Departure.conditions`,
  `analysis/diagnostics.py:395-401,712-765`, on the wire at `core/series_diagnostics.py:1049-1056`)
  states its conditions, checks them and says insufficient when one fails. Every other model
  checks its preconditions ad hoc and reports them in one of five ways:
  - prose in `reason` (SPC `mode=insufficient_data`, verdicts `reasons`, seasonal
    `insufficient_history`): these name the required and observed values but list none of the
    conditions that passed;
  - a caveat code that does not change the label (`baseline_not_calm`, `seasonal_not_in_baseline`,
    `few_over_threshold`, `constant_reference`, `quantile_series`, `low_n_tails`);
  - `None`, which the caller reads as "nothing found";
  - a `flagged` assumption (Little's `assumptions[{name, status, detail}]`: the closest thing to
    the reference shape, but `flagged` never changes the verdict);
  - nothing at all.
- **Mergeability (principle 10) is enforced at the query and tool entry points** (percentile
  aggregation is refused in `exprkind`, `fleet`, `filter`, `query_distribution`, seasonal-dist).
  It is **not enforced inside the time-merge helpers**:
  - `lod()` drops its `kind` argument (`analysis/resample.py:87`), so every coarsened dataset
    merges as a count-weighted sample mean, whatever its kind;
  - several callers pass no kind at all, so ratio and unknown datasets get merged too.
- **The worst silent outcomes are confident labels from a model that did not apply**:
  - a zero-variance reference gives `p = 0` (verdicts, seasonal);
  - `stable` is reported when no test judged the judged points;
  - an exact `level_shifted` comes from a sample-and-hold gauge;
  - SPC out-of-control results rest on a normal marginal that was never checked;
  - the seasonal reference falls back silently to the preceding windows;
  - Little's law calls a process offset "measurement system".
- **Calibration covers the models' nulls well at their design points.** It does not cover the
  edges where the conditions would bite:
  - SPC only with 1000-point baselines;
  - verdicts only at a 1-minute step with 4 'previous' windows;
  - Little's law only with Poisson arrivals and latency CV 1 (`littles_sim` supports `batch` and
    `service_cv`, but no test uses them);
  - fleet only with members of equal noise;
  - nothing for KPSS, variance ratio, `exact_steps`, fraction_over or the profile.

A parallel fix (`telemetry-nerd-1qnq`, in progress) handles the departure test's born-counter
case: no history means insufficient, and it adds a spread source. That case is not repeated here.
Where it touches a gap below (the profile spread's self-check, G8), the gap says so.

## Table

"On failure":
- **refuse**: an error with a hint;
- **insufficient**: an insufficient_data or not-applicable status that names the condition;
- **fallback**: silently uses a weaker estimate or another model;
- **runs**: runs anyway;
- **caveat**: runs, adds a caveat code, and the label stands;
- **None**: the model returns nothing, which reads as no finding.

"Listed" says whether the result lists the checked conditions in the reference shape
(`{condition, required, observed, met}`). "prose" means named in text only.

### analyze / diagnostics (`analysis/diagnostics.py`, `analysis/excursion.py`, `analysis/stability.py`, `analysis/spc.py`)

| Model | Condition | Checked (file:line, threshold) | On failure | Listed |
|---|---|---|---|---|
| diagnose | enough points | diagnostics.py:862 `MIN_DIAGNOSE_POINTS=16` (2 x `MIN_SEGMENT`) | insufficient | prose |
| diagnose | a judging model applies to the judged points (chart, excursion or departure) | **not checked**: with a zero-MAD baseline at a non-zero median, all three decline (spc.py:351, excursion.py:188, diagnostics.py:654), and an empty label list becomes `stable` (diagnostics.py:1111-1118). Reproduced: baseline 5.0 x 20, judged 3 steps at 6.0 gives `stable` | **runs** (`stable`) | no |
| diagnose: trend / shift / KPSS / variance / period labels | n_eff >= `MIN_N_EFF=10` | diagnostics.py:954-967 adds `insufficient_data`, but `level_shifted`, `drifting`, `periodic` and `noisy` are still appended (:970, :1010, :1073, :1089-1107) | runs, labels kept | prose |
| `_baseline_calm` (k9sn) | the baseline is one process (no tail of an earlier episode) | diagnostics.py:797-817 (the excursion scan on both halves) | **caveat** `baseline_not_calm` only (:899-900): chart, excursion and departure still judge against it | no |
| `_baseline_calm` | enough baseline to test | :807 `< 2 x MIN_SEGMENT = 16` | returns None, read as calm | no |
| departure_from_zero | sparse baseline (median 0, MAD 0) and >= 8 baseline steps, an event judged | :652-658 | None (the chart or excursion model is used instead) | no |
| departure: `history_one_rate` | the history is one rate with the range's baseline | `history_check` :338-388, Bonferroni over splits, p >= 0.01 | insufficient | **yes** |
| departure: history self-check testable | >= 1 cluster and 2 windows in the joined baseline | :362, :368 return None, read as passed | the history joins untested (consistent when it holds no events) | yes, as met |
| departure: `spread_or_long_baseline` | a clean spread, or >= `HISTORY_THIN_STEPS=360` baseline steps | :729-736. **360 is fixed**, measured only at 13/9 and 16/16 judged steps; the rationale (an episode as long as the judged window is rare) scales with the judged steps | insufficient | yes |
| departure: `departs_from_range_baseline` | with history joined, also significant against the range's own baseline | :752-765 | insufficient | yes |
| departure: profile spread | the profile's 30 d counts are one rate (stationary) | **not checked**: `spread()` on the profile (:693-699) whenever `h_check is None` | runs | no (`dispersion_source=profile`) |
| departure: clustered model | clusters shorter than the judged window | assumed | runs | `assumes` text |
| count_chart | the departure's conditions | count_chart.py:121 `clustered = dep.failed is None`; the conditions are evaluated only when the whole-window Poisson p < 0.01 (diagnostics.py:716) | a single step over its clustered limit can be flagged with no condition evaluated | `conditions` when evaluated |
| excursion | >= 8 baseline points, MAD > 0, some point judged | excursion.py:184-189 | None | no |
| excursion | baseline free of the episode | assumed (docstring :29) | runs | method |
| excursion | continuous, roughly symmetric noise (normal / t4) | **not checked**: calibrated on white, AR, t3 and lognormal noise; lognormal(1) gives 0.88-1.0% against the 1% bound; never calibrated on low-count discrete series | runs | no |
| structure / changepoints | >= 2 x `MIN_SEGMENT=8`; AR(1) noise | stability.py:211; cautious phi + 1 SE (:170); FAR documented as ~2% at phi 0.9 and ~3.5% under 40 points (:38-44) | None / runs | `shift_method` |
| exact_steps | 2-4 constant segments >= 8, flickers <= 1 per 8 | stability.py:311-339 | None (the noise model judges) | method |
| exact_steps | **not a sample-and-hold source** (refresh much finer than a segment) | **not checked** ("the caller's job", :283, :306-308) | **runs**: an exact `level_shifted`, special cause (diagnostics.py:970-990) | method text |
| trend | enough n_eff; linear form | no gate in `trend()` (df `max(ne-2,1)`, :113) | runs | no |
| kpss | n and n_eff enough for asymptotics | none (fixed lag `12(n/100)^0.25`, :366) | runs (`noisy`, common cause) | stat/p |
| variance_ratio | n >= 48, MAD > 0 | :389, :393 | None | no |
| variance_ratio | n_eff per third | **not checked** (:395-398) | runs (`noisy`, special cause) | no |
| shape | n for skew / kurtosis / bimodality | none; point thresholds (:455, :459) | runs | flags |
| periods (confirm_periods) | n >= `MIN_POINTS=32`; AR(1) background | diagnostics.py:867 (`no_period_search`) | the period search is skipped, with a caveat | caveat |
| control_chart | baseline >= `MIN_BASELINE=30`, MAD > 0, n_eff >= `MIN_BASELINE_EFF=10` | spc.py:314, :351-357, :361-366 | insufficient | prose (`reason`) |
| control_chart | baseline covers >= 2 cycles of each period | spc.py:328 | **fallback** to a flat centre, caveat `seasonal_not_in_baseline` (:333) | caveat |
| control_chart | near-normal marginal (3-sigma rate, `RULE_RATES`, the Poisson count in `beyond_rate`) | **not checked** (spc.py:51-55, :419) | **runs**: heavy tails, skew or discreteness give out-of-control results, special cause through `detector_source` (diagnostics.py:205-216) | no |
| control_chart | independent points; not near a random walk | lag-1 phi switches to AR(1) residuals (:385); phi > 0.9 caveat (:399) | adapts / caveat | `mode`, caveat |

### verdicts (`analysis/verdicts.py`, `core/verdict_ops.py`): binding_verdict

| Model | Condition | Checked | On failure | Listed |
|---|---|---|---|---|
| level_test (Student t) | >= `MIN_CYCLES=3` reference levels, also after atypical exclusion | verdicts.py:117, :123 | insufficient | prose; the typical-only reason (:888, :1052) omits the observed count |
| level_test | sd > 0 (a noise floor) | :126-130: `max(var(L), mean(V))`; sd = 0 gives `t = inf`, `p = 0` | **runs: flagged at p = 0** | no |
| judge_values | within-window sigma > 0 | :1011-1012 sets sigma = 0 and the level test still runs | **runs** (`changed`, special cause; values have no dispersion, :617) | caveat `constant_reference` |
| level_test | the reference is stable and exchangeable with now (no trend across the 'previous' windows) | **not checked** (only atypical levels are excluded, k >= 4) | runs | no |
| judge_values / judge_counts | now's window coverage | **not checked** (3 points of 60 is enough: :982; counts need N0 > 0 only: :795) | runs | no |
| autocorrelation (tau) | >= 8 residuals | :428, :763, :1010, :1038 | **fallback** to tau = 1 (independence) | no |
| typical dispersion | phi per reference window: >= 3 blocks with events | :826 | that window is dropped; with no phi at all, typical = independence | `assumes` |
| cautious dispersion | enough reference windows to bound the noisiest | **not checked**: `max(phis)` over 1-2 windows (:852) | runs | `dispersion_reference` |
| cautious dispersion, no reference phi | a clean spread or a long baseline (as the departure's `spread_or_long_baseline`) | **not checked**: the judged window's own phi x tau; one judged step means one cluster (:853-856) | **fallback** (`dispersion_source=judged`) | `dispersion_source` |
| sparse switch (student_t / exact_t_blend / exact_conditional) | >= `MIN_EXPECTED=5` clusters per window for the t; exact at <= 1 | :141, :161-166, :184; counts events only, not non-events (:873) | another applicable model is used, and named | **`level.test`, `t_weight`** (the right pattern) |
| exact_count_p | one rate in every window | stated only (:180-183, `SPARSE_METHOD`); calibrated at log-sd 0.5 only | runs | method |
| episode_stage (CUSUM) | >= `MIN_BLOCKS=8` blocks in now, >= 8 reference residuals, scale > 0 | :507, :516, :524-525 | None, **then onset = `before_window`, pattern = `level`** (:704-706, :957-958, :1053-1054), worded "already at the time range's start" (verdict_ops.py:1084-1085) | counts: caveat `few_events_for_onsets`; values: nothing |
| episode_stage | the null h matches the counts (skew) | :544-546, simulated h; **skipped when there is no reference phi** (:910-911) | normal h is used | caveat `skewed_counts` when evaluated |
| holds_cautious | an episode holds under the cautious model | :616-621: any episode counts, even when no cautious null was built | special cause | `models` text |
| share_threshold (latency) | >= `MIN_OVER=20` above the edge per window | :1207, :1225-1230 | **fallback** to the nearest edge with fewer; judged | note `few_over_threshold` |
| distribution role | common bucket edges | verdict_ops.py:620-626 | refuse | error |
| near_bound | runs of >= `NEAR_RUN=3` **steps** | :63-64 (fixed in steps, not time) | rule | `near_bound.rule` |

### Little's law (`analysis/littles.py`, `core/littles_ops.py`): check_littles_law

| Model | Condition | Checked | On failure | Listed |
|---|---|---|---|---|
| inputs | measured concurrency; W a mean; gauge; independent instrument; >= `MIN_SUBSTEPS_PER_WINDOW=8` scrapes; >= 2 windows | littles_ops.py:378-415, :424-434, :641-662, :160-180 | refuse | error |
| inputs | latency in a time unit | :489-509; an unknown unit is **assumed seconds** | runs | caveat `latency_unit_assumed`, assumption `assumed` |
| inputs | same label sets across signals | :874-884 | runs | assumption flagged |
| total over groups | each sub-step sums the same members across L and lambda W | **not checked** (littles.py:1155-1177; littles_ops.py:826-829); the `window_alignment` text says the opposite (:1022-1023) | runs (an L_low transient, special cause) | no |
| judge (per window) | >= `MIN_SUBSTEPS=4` sub-steps; traffic | littles.py:275-292 | insufficient / `no_traffic` | window `verdict`, `reason` |
| judge | steady state | `_drift` :184-197 (`STEADY_CHANGE=0.10`), **skipped below 6 sub-steps (:185)** | caveat (flag `not_steady`; window still labelled) | assumption flagged |
| judge | W <= T/10; >= 10 gauge samples; flow balance | :410-431 | caveat (flags) | partly (`few_gauge_samples` is missing from `assumptions`) |
| measurement interval | edge straddle with latency CV 1; Poisson scrape fragments | assumed (:333-349) | runs | METHOD |
| common-cause envelope | Poisson arrivals, latency CV 1 | `k_arrivals` / `k_latency` computed (:398-399) but used only below `MIN_SPREAD=5` windows (:713) | **runs** (with >= 5 windows, whatever k) | `assumes` text |
| spread envelope | enough windows for a MAD spread | `MIN_SPREAD=5` (:59, :690-703) | below 5: the cautious envelope, undetermined (good); at 5-7, a MAD of 5-7 values is trusted | `label_rests_on` |
| systematic offset `_level` | >= 3 basis windows | :572-573 | **fallback** to pooled sub-steps (measurement-only SE) | no |
| systematic offset | the level comes from steady windows | :647: steady when most windows are steady, **else all windows** | **runs**, labelled "measurement system"; the `steady_state` text (littles_ops.py:919-924) says non-steady windows are left out | contradicting text |
| `_growing` (drift / leak) | >= 6 windows | :1138 | None, silently | no |
| `_load` (peak phase) | the peak is beyond noise | fixed ratios `PEAK_LAMBDA=1.1`, `PEAK_W=1.5` (:50-51) | runs | `phase` |
| promotion | >= 4 baseline windows; >= 3 episodes | :1031-1032, :1049 | skipped (false-negative side) | partly |

### fleet (`analysis/fleet.py`, `analysis/fleet_clusters.py`, `core/fleet_ops.py`)

| Model | Condition | Checked | On failure | Listed |
|---|---|---|---|---|
| preconditions | no percentiles; one unit; >= 5 members; unique members | fleet_ops.py:147-148, :317-327, :180-197 | refuse | error |
| coarsening (> 1440 steps) | merged by the dataset's merge kind | **not checked**: `lod()` without `meta.merge_kind` (:161-163), and `lod` drops kind anyway (resample.py:87) | **runs**: ratio and unknown datasets are averaged | caveat `coarsened` |
| outlier tests | >= 10 tested members | fleet.py:27, :653-656 | no tests; `outliers: []` looks the same as "tested, none" | caveat `too_few_members_for_outliers` |
| member tested | >= `MIN_OBS=10` z values and >= 50% alive (fixed, not scaled by tau) | :32, :642-645 | untested | counts only |
| member noise comparable | exchangeable noise (traffic, n_eff) | **not checked** (`MEMBER_ERROR_NOTE` fleet_ops.py:80-83) | runs: a low-traffic or short-lived member reads as a special-cause outlier | note text |
| local spread | non-degenerate | `_pooled` :103-113 falls back to the window-wide sigma; MAD becomes mean-AD (:102, :187) | **fallback** | no |
| heavy tails | the tail check has power (q x n_eff >= ~5) | **not checked** (:888-905) | runs (the t bar is kept) | no |
| Gumbel bar after heavy tails | a fit exists | :939-951: a point mass or tied peaks give `-inf`, "the t bar stands" | **fallback** to the light-tail t bar; caveat suppressed (:770) while `tests.heavy_tailed_noise` claims Gumbel bars (fleet_ops.py:760-764) | contradicting text |
| homogeneous fleet | <= 10% named, or a split accepted | `many_outliers` :50, :682-683; clustering | outliers still special cause when no split is accepted | caveat |
| change test | >= 10 members with a change | :699-703 | silently off (Bonferroni still /3) | no |
| clusters (SigClust) | >= 10 complete members; groups >= 5 | fleet_clusters.py:147-152, :287-298 | no split | `split_tests` |
| heat payload | marks the model actually applied | fleet_payloads.py:35-36 uses whole-fleet outliers even when groups replaced them (fleet_ops.py:204-205) | wrong marks | no |

### seasonal / seasonal-dist / spectrum / autocorr / operating profile

| Model | Condition | Checked | On failure | Listed |
|---|---|---|---|---|
| seasonal compare | >= `MIN_CYCLES=3` usable cycles; per-cycle coverage >= `MIN_COVERAGE=0.5` | seasonal.py:437, :430 | insufficient (`insufficient_history`) / cycle excluded | prose with required and observed; `excluded[]` |
| seasonal compare | now-window coverage | **not checked** (only `n == 0`, :482) | runs | no |
| seasonal scheme choice | the reference with the series' cycle (1d/1w) is usable | **not checked**: `choose` scores only sufficient schemes (:564), `pick_scheme` (:569-576) takes `previous`; `profile_period` is reported (seasonal_ops.py:316, :332) but not used | **fallback** to the preceding windows, labelled "no daily/weekly cycle helps" (seasonal_ops.py:302) | `scores` omits the scheme |
| seasonal `_level` | sd of cycle levels > a noise floor | **not checked** (seasonal.py:356-363; compare `_atypical` :339) | **runs**: identical cycles give h99 = 0, so any deviation is flagged | no |
| seasonal tau | >= 8 observations per row | :266-272 | **fallback** to tau = 1 | `n_eff` |
| seasonal detectors | power (k = 3 gives t(0.995, 2) ~ 9.9; outside-band with n_eff <= 2 cannot reach p < 0.01) | **not checked** (:385-411) | `usual` / common cause | no |
| seasonal residual pool | >= 200 / 2 x `BLOCK_MIN` | :475, :277-279 | caveat `small_residual_pool`; one global block | caveat |
| seasonal_dist | histogram known; common bucket edge; cycles and coverage | seasonal_dist_ops.py:137-138, seasonal_dist.py:188, :191 | refuse / insufficient | prose |
| seasonal_dist | >= `MIN_OVER=20` above the threshold | :233, ops :206 | runs | caveat `few_over_threshold` |
| seasonal_dist | now coverage | `Hist.coverage` computed (ops :123) but never checked | runs | no |
| spectrum op | >= `MIN_POINTS=32`, <= 50% gaps, not constant | signal_ops.py:270-276 | series skipped | `skipped[].reason` |
| spectrum | >= 2 cycles; Nyquist on the step | spectrum.py:112-113 | grid limited | `limits` |
| spectrum | step >= series interval / rate window (no fake resolution, no aliasing) | **not checked** (`resolution_ms` unused in signal_ops) | **runs**: a peak at the scrape interval can be significant | no |
| spectrum peak `significant` | not a sampling artifact (window > 0.1); local contrast measurable (>= 8 neighbours); not at the edge of the grid | computed (:128-129, :192, :204) but **not part of `significant`** (:205); `local_ratio=None` counts as met | **runs**: a significant peak, `evidence`, `seasonal_hint` | per-peak fields, not as conditions |
| ar1 / tau_int | >= 3 pairs; tau much less than n | autocorr.py:367-368 (phi = 0, i.e. white); negative phi clipped (stability.py:498) | fallback | `ar1_phi` |
| operating profile | >= `MIN_BUCKET_N=3` per bucket in >= 90% of buckets | profile.py:233, :252 | model ineligible, falls to `none` (:259) | `eligible` on the model, **not in `summary()`** (profiles.py:224-234) |
| operating profile | mergeable input (principle 10) | profiles.py:136-137 accepts quantile expressions; medians, MAD, seasonal medians and cross-series pooling of percentile values (profile.py:191-207, :233, :409) | **runs** | caveat `quantile_series` |
| operating profile | tail n >= 10/(1-q) (2000 for p0.5 / p99.5) | `TAIL_N=200` caveat (profile.py:32, :379); 30 d hourly is <= 720 | **runs** | caveat `low_n_tails` |
| operating profile | stationary over 30 d | **not checked** | runs (its spread is also the departure's clean spread) | no |
| profile shape / counts lookup | same series | profiles.py:256, :280: exactly one series is returned **whatever its labels** | runs | no |
| profile reference | step <= 1 h and divides 1 h; plain series | profile_reference.py:446-454 | refuse | error |
| profile reference | a seasonal model was tested | `none` gives all hours, labelled "no seasonal pattern found" (:484-495) even when the models were **ineligible** | runs | label |

### tier-1 ops, distributions, merging, scan

| Model | Condition | Checked | On failure | Listed |
|---|---|---|---|---|
| lod / rebucket | merged by the kind's rule | resample.py:80 keeps UNMERGEABLE at its own step, but **:87 `rebucket(buckets, new_step)` drops `kind`** (time_mean, max, min and sum all merge as sample_mean; confirmed by running it) | **runs**, wrong values | caveat `coarsened` |
| lod callers | pass the merge kind | signal_ops.py:227, :252; fleet_ops.py:162; panel_payloads.py:399, :411, :501 pass none | **runs**: ratio and unknown datasets merged | `coarsened` |
| rebucket | known counts for sample_mean | resample.py:39-41 | **fallback** to a plain mean | no |
| analyze `_prepare` born-ratio fill (wr6j) | parts on the dataset's own grid | signal_ops.py:235 `step == meta.step_ms` | **fallback**, when coarsened, to the raw PromQL ratio "born at the fault" | `coarsened` only |
| query | no percentile aggregation; catalog non-mergeable | exprkind.py:206-249; service.py:687-696 | refuse / caveat with `allow_nonmergeable` | error / caveat |
| query | a percentile carries n >= 10/(1-q) | `count_expr` only for simple shapes (exprkind.py:188-203) | **runs**: shown and citable without n | caveat `n_unknown` |
| query | the q-th observation lies in a finite bucket (no clamp to the top `le`) | **not checked** | runs | no |
| query_distribution | step >= 2 series intervals | service.py:891-902 | refuse | error |
| column_quantiles / summarize | n >= 10/(1-q) per column | quantiles.py:58; summary.py:493 | that column's q is omitted | `low_n_columns` |
| Q-Q / ECDF / CCDF marks | n per box; >= 10 above | UI fade only (ui/src/chart/distribution.ts:76-150); the server checks shape only (plot_table.py:337, spec.py:346, :419) | faded | visual only |
| fraction_over | n > 0; n >= `DIST_N_MIN=20` (fixed for any tail) | fraction.py:55; service.py:1029 | `no_data` / caveat `low_count` | caveat |
| fraction_over | independent observations (Wilson); tail count >= 10 | **not checked** (service.py:1018) | runs, ci95 too narrow under clustering | method |
| fraction_over | histogram sound (`missing_inf`, `non_monotonic`) and window columns complete | detected in histogram.py:57-66, :195, **not propagated** | runs | no |
| filter | cutoff >= 2 x step; band ratio; cutoff <= span/2 (total span, not segment) | filters.py:39-52 | refuse | error |
| filter | kind mergeable over time (no ratio, unknown or max) | **not checked** | **runs** (a mean of ratios) | no |
| filter | enough interior points | `weak_filter`, `filter_edges`, `mostly_edge` (signal_ops.py:415-417) | caveat | caveats |
| marginal (samples basis) | >= `SAMPLE_N_MIN=20` steps (not n_eff); percentiles not pooled across series | marginal.py:17, :27-29; panel_payloads.py:284 pools k series | faded + caveat / **runs** | `n_min`, label |
| characteristic_range (scan) p1/p99 | n >= 10/(1-0.99) = 1000 | `RANGE_MIN_SAMPLES=30` (samples.py:134, :174) | **runs**, stored as a catalog `typical_range` claim (workspace_service.py:986-992) | no |
| counter / gauge verdict | raw samples; >= 10 samples, >= 5 increases | samples.py:17-20 on **bucket means** (service.py:3365-3372) | `inconclusive`, or a type claim at confidence 0.6 | no |
| coverage_check | share of expected samples >= 0.5 | coverage_check.py:53-54 (no absolute minimum count) | block / warn | caveats |
| entities active_recent | recent window >= a few series intervals | `recent="5m"` fixed (entity_ops.py:98) | runs | text |

No statistical model in `core/retro_ops.py`, `entity_ops.py` (beyond the window above),
`code_ops.py`, `uncertainty.py`, `bootstrap.py`, `presence.py`, `analysis/outcome.py`,
`reference.py` (refuses misaligned steps), `profile_reference.py` (refuses unfit steps) or
`core/binding_ops.py`.

## Calibration evidence and known limits

- **Departure** (test_diagnostics.py:648-805): history / episode / profile nulls and the regime
  change at the range start (4063bc2 numbers). `HISTORY_THIN_STEPS` was measured only at 13/9 and
  16/16 judged steps.
- **Excursion** (excursion.py:30-34, scripts/calibrate_excursion.py): no-change series of 24-60
  points, white, AR, t3 and lognormal noise. Cautious false alarms are <= 0.12%, but 0.88-1.0%
  for lognormal(1), close to the 1% bound. No discrete low-count calibration. Low power at
  10-20 sigma is known (`voj8`).
- **Changepoints** (test_stability.py:54-86): <= 9/400 at phi 0-0.6, ~4% at phi 0.9 (documented).
  KPSS, variance ratio, shape and `exact_steps` are not calibrated.
- **SPC** (test_spc.py:99-130, :221-240, :303-320): only 1000-point baselines. Nothing at the
  `MIN_BASELINE=30` / `MIN_BASELINE_EFF=10` edge and nothing non-normal.
- **Verdicts** (test_verdicts.py with verdict_sim, 1-minute steps, N=60, K=4 'previous'):
  - quiet nulls 1-1.5%;
  - the typical model flags 6.8-13.8% of clustered sparse nulls, reported as undetermined
    (`wlym`);
  - low power at 1-5 clusters per window (`xdjl`);
  - heavy-tailed cluster sizes (`kqzd`);
  - the recurring-step gate fires 2-2.5% against a nominal 0.8-1.3%.
  - Not covered: 1d/1w schemes, other steps, constant references, a trend across reference
    windows, windows under 8 blocks.
- **Little's law** (test_littles.py): M/M/c only, about 12 windows. `xfail(strict)` mvjm: at
  rho 5 with jitter, ci95 holds the drain window's R only ~92% of the time. `batch` and
  `service_cv` in littles_sim are unused. See also `noj` and `p6j`.
- **Fleet** (test_fleet*.py): homogeneous normal AR(0.6) members at m = 30 and 100; t(3)/t(4).
  Both-mode episodes give 2.6% at t(4) (`db0`). Nothing for m 10-29, unequal member noise,
  short-lived members or missing data.
- **Seasonal** (test_seasonal.py:166-189): one scheme (1w), k = 4, 96 points. `previous`, `1d`,
  scheme choice and short windows are uncalibrated.
- **Seasonal-dist** (spec): k = 3 and n = 300 give 0% power, so a `usual` there carries no
  information.
- **Spectrum** (test_spectrum.py): white and AR FAP, steps. Nothing for step < series interval,
  sampling-artifact peaks or `local_ratio=None`.
- **Profile**: no `-m calibration` test (one 60-seed check reported in the spec).

## Gaps, ranked by risk of a wrong label

Highest first: a silent fallback or a run-anyway that can yield a confident wrong label.

1. **G1 (`09qv.2`). Time merging ignores the merge kind** (principle 10).
   - `lod` drops `kind` (resample.py:87).
   - `lod` callers pass none: signal_ops.py:227, :252; fleet_ops.py:162; panel_payloads.py:399,
     :411, :501.
   - `filter` smooths ratio, unknown and max kinds (signal_ops.py:405).
   - `rebucket` falls back to a plain mean when counts are unknown (resample.py:39-41).
   - Every coarsened analyze, spectrum or fleet run on a time_mean, max, ratio or unknown
     dataset judges wrong values.
   - Condition `mergeable_over_time`: kind not in UNMERGEABLE, merged by the kind's rule. On
     failure: keep the native step, or refuse with a "shorter range" hint.
2. **G2 (`09qv.3`). A label is given when no judging model applied** (diagnostics.py:1111-1118). With a
   zero-MAD baseline at a non-zero median, chart, excursion and departure all decline, and the
   series reads `stable` (reproduced).
   - Condition `judged_by_a_model`: at least one of chart, excursion or departure ran on the
     judged points.
   - Also, `_baseline_calm` failing is only a caveat (:899-900). Condition `baseline_calm`: on
     failure the verdict is insufficient (or the clean half is used, and the result says so),
     with "untestable (< 16 points)" listed rather than read as calm.
3. **G3 (`09qv.4`). Zero-variance references flag at p = 0.** Verdicts `level_test` and `judge_values`
   (verdicts.py:126-130, :1011-1012) and seasonal `_level` (seasonal.py:356-363). A quantised
   gauge or replica count reads as a special-cause change.
   - Condition `noise_floor`: sd > 0, or a stated resolution floor.
4. **G4 (`09qv.5`). The born-ratio fill is skipped when analyze coarsens** (signal_ops.py:235). It falls
   back to the PromQL ratio that wr6j showed is born at the fault.
   - Condition `ratio_parts_on_grid`: coarsen the parts as counts, else insufficient.
5. **G5 (`09qv.6`). The seasonal reference falls back silently to `previous`** (seasonal.py:550-576;
   seasonal_ops.py:286-302; seasonal_dist_ops.py:203-205, :253-254). When 1d or 1w are
   insufficient, adjacent windows at a different time of day become the band, and the label says
   "no daily/weekly cycle helps".
   - Condition `seasonal_reference_applies`: when `profile_period` shows a cycle, the scheme
     must match it, else insufficient naming the scheme's usable cycles.
6. **G6 (`09qv.7`). SPC and the excursion test assume a near-normal, continuous marginal** (spc.py:51-55,
   :419; excursion.py). Heavy-tailed, skewed or low-count discrete series give out-of-control
   results that become special cause.
   - Condition `marginal_near_normal` (the baseline's `shape()` intervals) and, for discrete
     data, `counts_not_sparse`. On failure: an empirical band where n allows, else insufficient.
7. **G7 (`09qv.8`). `exact_steps` does not check for sample-and-hold** (stability.py:294-339). A slowly
   refreshed gauge yields an exact `level_shifted`, special cause.
   - Condition `refresh_finer_than_segments`: series interval x 8 < median constant-run length
     fails.
8. **G8 (`09qv.9`). The profile spread is used without a self-check** (diagnostics.py:693-699). It is the
   departure's clean spread whenever no history failed. A level change inside the profile's 30 d
   changes D.
   - Condition `profile_one_rate`: the `history_check` split on the profile counts.
   - Coordinate with `1qnq`, which may make the profile the born counter's spread source.
9. **G9 (`09qv.10`). `HISTORY_THIN_STEPS=360` is fixed** (diagnostics.py:81, :736). Its rationale (an
   episode as long as the judged window is rare) needs several judged windows of baseline. For a
   200-step judged window, 360 steps is under 2 windows.
   - Scale it as `max(360, k x judged_steps)`, k from a calibration at long judged windows.
10. **G10 (`09qv.11`). Verdicts' cautious model without cautious knowledge.**
    - The judged window's own phi stands in with no reference phi; one judged step means one
      cluster (verdicts.py:850-856).
    - `max(phis)` over 1-2 windows (:852).
    - An episode counts as cautious with no cautious null (:616-621, :910-911).
    - Conditions `dispersion_estimable` (>= MIN_CYCLES phis) and `spread_or_long_baseline` (as
      the departure's). On failure: p_cautious null, so the result is at most undetermined.
11. **G11 (`09qv.12`). Verdicts assert onset and pattern when the onset stage did not run** (verdicts.py:704-706,
    :957-958, :1053-1054; verdict_ops.py:1084-1085).
    - Condition `onset_detectable` (>= 8 blocks, >= 8 reference residuals, scale > 0). On
      failure: onset and pattern null.
12. **G12 (`09qv.13`). Little's law: the systematic offset on non-steady or too few windows.**
    - All windows are used when most are not steady (littles.py:647), labelled "measurement
      system", while the text claims the opposite (littles_ops.py:919-924).
    - A pooled fallback below 3 windows (littles.py:572-573).
    - Conditions `steady_majority` and `windows_for_level`.
13. **G13 (`09qv.14`). Fleet: the light-tail bar is used after heavy tails were detected** (fleet.py:939-951,
    :770; contradicting text at fleet_ops.py:760-764). The heavy-tail check has no power on small
    fleets (:888-905).
    - Conditions `tail_model_fitted`, `tail_check_power`.
14. **G14 (`09qv.15`). Spectrum: `significant` ignores conditions it computed.** Sampling artifact,
    `local_ratio=None` counted as met, `at_limit` (spectrum.py:128-129, :192-205). There is also
    no step vs series-interval / rate-window check (spectrum.py:113; signal_ops.py:315-332).
    Significant peaks emit evidence and a seasonal hint.
    - Conditions `not_sampling_artifact`, `local_contrast_measurable`, `inside_resolvable_range`,
      `step_resolves_period`.
15. **G15 (`09qv.16`). The operating profile on quantile series** (principle 10: profiles.py:136-137;
    profile.py:191-207, :233, :409) and tails below the n rule (`TAIL_N=200`, profile.py:32,
    :379).
    - Conditions `mergeable_input`, `tail_n`.
16. **G16 (`09qv.17`). Profile identity and eligibility.**
    - A single series is returned whatever its labels (profiles.py:256, :280).
    - Ineligible models fall to `none`, labelled "no seasonal pattern found"
      (profile_reference.py:484-495); `eligible` is missing from `summary()`.
    - Conditions `same_series`, `seasonal_models_eligible`.
17. **G17 (`09qv.18`). Fleet member comparability and homogeneity.**
    - Low-traffic or short-lived members are judged against an exchangeable-noise fleet
      (fleet.py:642-645; fleet_ops.py:80-83).
    - Unsplit heterogeneous fleets still name special-cause outliers (fleet.py:682-683).
    - Silent local-spread fallbacks (:102-113).
    - The heat payload marks superseded outliers (fleet_payloads.py:35-36).
    - Conditions `member_n_eff`, `member_events_per_step`, `homogeneous_fleet`, `local_spread`.
18. **G18 (`09qv.19`). Little's law's Poisson / CV-1 envelope and edge term** (littles.py:333-342, :712-714).
    They ignore the measured `k_arrivals` / `k_latency` and are uncalibrated under bursty arrivals
    or heavy-tailed latency.
    - Condition `poisson_envelope_applies`, plus calibration with `batch` and `service_cv`
      (related to `noj`).
19. **G19 (`09qv.20`). Little's law, other.**
    - Totals sum different member sets per sub-step (littles.py:1155-1177).
    - `_drift` skipped below 6 sub-steps (:185).
    - `_growing` returns None silently (:1138).
    - The fixed peak ratios (:50-51).
    - Conditions `same_members_per_substep`, `steady_check_ran`, `windows_for_drift`,
      `peak_beyond_noise`.
20. **G20 (`09qv.21`). Noise-model gates in diagnose.**
    - Labels are kept with n_eff < 10 (diagnostics.py:954-1107).
    - `variance_ratio` has no n_eff floor per third (stability.py:395-398) and emits `noisy`,
      special cause.
    - KPSS has no small-n check (:361-376).
    - SPC's flat-centre fallback when the baseline misses a cycle (spc.py:327-334).
    - Conditions `n_eff`, `n_eff_per_third`, `baseline_covers_cycles`.
21. **G21 (`09qv.22`). Verdicts and seasonal: now-window coverage, the tau = 1 fallback, reference
    stability, power.**
    - Verdicts: verdicts.py:428, :763, :982, :1010, :1038.
    - Seasonal: seasonal.py:266-272, :385-411, :482; seasonal_dist_ops.py:123.
    - The verdicts exact test's one-rate assumption (:180-183).
    - The `MIN_OVER` threshold fallback (:1225-1230).
    - Conditions `window_coverage`, `autocorrelation_estimable`, `reference_stable`,
      `one_rate_across_windows`, `detector_power`, `threshold_supported`.
22. **G22 (`09qv.23`). fraction_over.**
    - Wilson assumes iid observations, with a fixed n >= 20 (service.py:1018, :1029).
    - Histogram caveats and coverage are dropped.
    - Conditions `tail_count`, `column_dispersion`, `histogram_sound`, `window_covered`.
23. **G23 (`09qv.24`). Percentiles without their n.**
    - `query` with `n_unknown` (exprkind.py:188-203; summary.py:359).
    - No +Inf-bucket clamp check.
    - `characteristic_range` p1/p99 at n >= 30, written as a catalog claim (samples.py:134,
      :174).
    - The samples-basis marginal pools percentiles across series (panel_payloads.py:276-284).
    - Conditions `percentile_n_known`, `quantile_in_finite_bucket`, `quantile_sample_count`.
24. **G24 (`09qv.25`). The count chart's per-step clustered limit without evaluated conditions**
    (count_chart.py:121; diagnostics.py:716). Conditions are evaluated only when the window's
    Poisson p < 0.01; a single step can exceed its clustered limit regardless. Verify first: it
    may be unreachable once G8 holds.
25. **G25 (`09qv.26`). Fixed constants that should scale**, and low-risk inputs:
    - `MIN_POINTS=32`;
    - `NEAR_RUN=3` steps;
    - `recent="5m"`;
    - `DIST_N_MIN=20`;
    - `SAMPLE_N_MIN=20` (steps, not n_eff);
    - fleet `MIN_OBS=10` (not tau-scaled);
    - `MIN_SUBSTEPS_PER_WINDOW=8`;
    - the filter span check on the total span;
    - the counter/gauge verdict on bucket means.

Existing cards that cover related limits (not refiled): `voj8`, `wlym`, `xdjl`, `kqzd`, `mhdv`,
`noj`, `p6j`, `db0`, `ywy8`, `h3q7`, `d57k`, `dal4`, `1qnq`.

## Proposed shared shape (part 2)

Build on `diagnostics.Condition` (4063bc2). Move it to `analysis/applicability.py` and use it
everywhere:

```python
@dataclass(frozen=True)
class Condition:
    name: str            # snake_case, stable: the vocabulary below
    required: str        # human text with the threshold ("a clean spread ... or >= 360 baseline steps")
    observed: str        # human text with the measured value
    met: bool | None     # None: not observable here (stated assumption, e.g. one_rate_across_windows)
    # optional, for machines and the UI
    threshold: float | None = None
    value: float | None = None
    hint: str | None = None    # how to get there: "a range starting earlier", "a coarser step"

@dataclass(frozen=True)
class Applicability:
    model: str                       # "departure.clustered", "spc", "level_test", ...
    conditions: tuple[Condition, ...]
    @property
    def failed(self) -> Condition | None: ...   # first unmet (met is False)
    @property
    def applies(self) -> bool: ...              # no condition with met False
```

Helpers: `check(name, required, observed, ok, ...)`, and `Applicability.extend()` to accumulate
across sub-models.

Wire shape, per model result: the 4063bc2 keys kept, plus `model` and optional fields:

```json
"applicability": {
  "model": "departure.clustered",
  "status": "applies | insufficient_data | not_applicable",
  "conditions": [
    {"condition": "spread_or_long_baseline", "required": "...", "observed": "...", "met": false,
     "threshold": 360, "value": 13, "hint": "a range starting earlier"}
  ],
  "insufficient": {"condition": "...", "required": "...", "observed": "..."}
}
```

Rules for part 3:

1. `met: null` marks a stated assumption that cannot be observed. It never makes the result
   insufficient, and it is listed so that principle 16's "assumes" is checkable.
2. `status`:
   - **insufficient_data**: a data-quantity or quality condition failed (a longer baseline, more
     events or members, a coarser step would fix it);
   - **not_applicable**: the input's kind or shape rules the model out (a quantile into a
     mean-based model, a ratio into a time merge).
   - A refusal stays an error only at the tool boundary, where nothing can be computed.
3. A model that switches to another applicable model (verdicts' student_t to exact_conditional
   is the existing good example) lists the condition that picked the switch, and names the model
   used (`model`), never silently.
4. A series' `verdict` is `insufficient_data` when the model its label would rest on did not
   apply and no other test found a change (the 4063bc2 rule). `stable` and `usual` need at least
   one applicable judging model (G2) with stated power where it is known (G21).
5. Keep `departure.conditions` and `departure.insufficient` as aliases for one release; the UI
   reads `applicability.status` for the "not drawn" captions (count chart, SPC).
6. Little's `assumptions[{name, status, detail}]` maps onto this shape: `ok` becomes met true,
   `flagged` becomes met false, `assumed` becomes met null. The difference is that a failed
   condition now changes the verdict.
7. Fleet gets a top-level `status` so that an empty outlier list is told apart from untested.
8. Condition names form a shared vocabulary in `docs/glossary.md`:
   - quantity: `enough_points`, `enough_events`, `enough_clusters`, `enough_windows`,
     `enough_members`, `n_eff`;
   - noise: `noise_floor`;
   - stability: `baseline_calm`, `history_one_rate`, `profile_one_rate`, `reference_stable`;
   - spread: `spread_or_long_baseline`;
   - resolution: `step_resolves_feature`;
   - merging: `mergeable_input`, `mergeable_over_time`;
   - percentiles: `percentile_n_known`;
   - distribution: `marginal_near_normal`;
   - coverage: `window_coverage`.
