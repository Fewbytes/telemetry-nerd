Diagnose a time series in one call: is it stable, drifting, level-shifted, periodic,
noisy, or is there too little data to say?

Runs: periods (Lomb-Scargle, confirmed against AR(1) red noise, not just white noise);
trend (99% interval, autocorrelation-adjusted); level shifts (CUSUM changepoints with
p (the bias-corrected point AR(1) model) and p_cautious, the label and the 99% interval
on the size resting on the cautious one; shifts_undetermined: material shifts the point
model alone sees, verdict undetermined, never a special cause; the method stated once per series,
stability.shift_method; a step between exactly constant segments is exact: exact true,
no noise model; between segments held at their levels (exact, or a quantised / held
gauge: condition noise_within_segments fails) p is the typical model's (0 when exact)
and p_cautious the held-level bound, label_rests_on held_level: a level changing at
random times, rare enough that the readings before saw none; undetermined unless under
0.01); KPSS stationarity; variance change; shape (skew, tails, zeros, bimodality); and
a control chart (SPC; on a heavy-tailed, skewed or coarse baseline, condition
marginal_near_normal failed, spc.marginal baseline_ranks: distribution-free deciding
detectors). Control limits come ONLY from the
baseline time range (default: first half of the range; or baseline_start/baseline_end, e.g.
a calm day before an incident), never from the data being judged; with autocorrelation
the run rules/EWMA/CUSUM use AR(1) residuals. Intervals use the effective sample size
n_eff, not n. Gaps are never interpolated (EWMA/CUSUM decay across a gap; a long gap
restarts them).
baseline: "window" (default: inside the dataset, as above) or a separately fetched
earlier time range, judged against with every point of the dataset: "previous" (the
preceding time range of the same length), "day" / "week" (the same time range on the previous
day / week, aligned by `tz` like compare_seasonal); baseline_cycles takes several
(previous <= 4, day <= 7, week <= 4) for a longer baseline. When the baseline spans
fewer than 2 daily/weekly cycles and the operating profile is seasonal, the centre line
follows the profile's seasonal shape (re-fitted without the judged hours): a seasonal
residual chart (spc.centre.seasonal = "profile"). Without a cached profile it is
computed first (bounded wait); `seasonal_centre` says what happened: profile,
computed_now, not_seasonal, pending (re-run shortly) or unavailable (why).
Returns per series: verdict, also, reasons (with numbers), and the sections; headline
numbers carry an `evidence` statistic for finding_create. Over 4096 steps the range is
merged by the dataset's merge kind (`conditions`: mergeable_over_time; a ratio over a
born counter from its parts' sums), not applicable for a ratio or unknown-kind
expression otherwise. Caveats: coarsened, gaps,
red_noise, short_baseline, near_random_walk, seasonal_not_in_baseline, no_period_search
(< 32 points: judged for shifts / trend / SPC, periods not searched), future_range (the
requested range's end is after now: the default baseline split over the first half of
the OBSERVED span only, not the full requested range), baseline_not_calm (the baseline
itself holds an excursion, e.g. the tail of an earlier, different episode: pass an
explicit baseline_start/baseline_end for a calmer stretch; under the cautious model the
condition `baseline_calm` fails and "stable" becomes insufficient_data), sample_and_hold
(each reading held over several steps, from the series interval or a refresh period in
the data: models count readings, the chart judges one point per reading), absent_as_zero
(an error/outcome counter series born on its first event, e.g. status_code=ERROR, was
read as 0 where its live sibling reports: a measurement-system assumption stated in
the series' `absent_as_zero` and `variation`; report it with any claim on that series).
Refused with a hint on percentile series, distributions and raw counters (use a rate).
Verdicts: stable, drifting, level_shifted, transient (a run of judged points away from
the baseline, then back), new_events (a counter born in the range, absent from its
history where its live sibling reported: its events are new since the history window,
onset at or before `stability.new_events.first_event`, not dated within the range),
periodic, noisy, undetermined (tested against the baseline, but only the optimistic
model calls it a change: both p values in the reasons), or insufficient_data (also when
no model judged the judged points: `conditions` judged_by_a_model / baseline_calm). With too short a baseline for control limits, or n_eff < 10,
`stability.excursion` tests the judged points against the baseline (baseline model and
cautious model; the label rests on the cautious one; cite its `evidence`). A ratio
A / B over one counter whose A outcome series is born on its first event (errors /
calls) is computed from its parts, A read as 0 where B reports (`ratio`).
Sources of variation (`variation` per series and dataset-wide, `source` on items and
evidence): limits / centre / sigma = common cause (the envelope; never chase points in
it); shifts, drift, significant detectors = special cause; gaps, partial / untrusted
data = measurement system; run-rule signals that cannot be told apart = undetermined.
Draw it with show(dataset, question, mark="spc", windows=[{start, end}] = the baseline).
