# Sources of variation per op

Principle 8 (`docs/principles.md`); spec §5.4. Each op labels what it reports; the label lives in `source` on items and on `evidence`
statistics and in the result's `variation` list (`{source, finding}`). Measurement-system items
come from the result's caveats.

| Op | `common_cause` | `special_cause` | `measurement_system` | `undetermined` |
|---|---|---|---|---|
| `analyze` (SPC) | control limits, centre and sigma from the baseline; stable or periodic structure; wandering or heavy-tailed noise; SPC signals on an in-control chart (no more than its false alarms) | signals of a significant deciding detector (Poisson-tested count; on a heavy-tailed, skewed or coarse baseline, `spc.marginal` baseline_ranks, distribution-free: `beyond_baseline_range` and the EWMA / CUSUM on baseline ranks); points after a material level shift on an out-of-control chart; level shifts significant under the cautious AR(1) model (`stability.shifts[].p_cautious`; between segments held at their levels, `label_rests_on: held_level`, under the held-level bound: a level changing at random times, rare enough that the readings before saw none); drift; variance change; a departure from an all-zero or mostly-zero baseline (sporadic events: an exact two-rate comparison, evidence `departure_from_zero` / `departure_from_sparse_baseline`) significant under the clustered-events model (`stability.departure.p_clustered`; say where its dispersion came from: `dispersion_source` history / baseline_spread / profile / judged); an excursion of judged points from the baseline significant under the cautious model (`stability.excursion.p_cautious`, a short baseline or n_eff < 10); new events on a counter born in the range (`stability.new_events`, verdict `new_events`, evidence `new_events`: absent from every history step while its live sibling reported, `conditions` met, clustered p < 0.01): say "new since the history window, first event at `first_event`", never date the onset within the range (it began at or before the first event) | gaps, partial / missing / untrusted data, post-gap spikes, coarsening, unknown input uncertainty | run rules on an out-of-control chart without a significant detector of their own; a level shift between held segments (exact, or a quantised / held gauge) whose held-level bound is >= 0.01: the readings changed, the source is not decided (a longer constant baseline would decide it); a departure from zero significant under the Poisson model only, or whose clustered model did not apply (`departure.status` insufficient_data, principle 19: `departure.insufficient` names the failed condition, required vs observed: a history at another rate, no clean spread on a short baseline, or a departure that does not hold against the range's own baseline (with no clean spread, e.g. a counter born in the range whose history reads as 0 events, `history_absent_as_zero`, only on >= 360 range baseline steps); never cite it as a change; with `longer_baseline`: analyze over that earlier start to decide it), an excursion significant under the baseline model only (both p values stated; verdict `undetermined`); `new_events` whose conditions failed (`new_events.insufficient`: absent with no sibling is unknown, not 0; too little history) or significant under the Poisson model only; a verdict `insufficient_data` because no model judged the judged points (series `conditions`: `judged_by_a_model`, or `baseline_calm` failed: the baseline holds an excursion; never report it as stable); a material level shift the point AR(1) model sees but the cautious one does not (`stability.shifts_undetermined`: `p` point, `p_cautious`; verdict `undetermined`) |
| `compare_seasonal` | the cycle-to-cycle band; a usual window | an unusual level, extremes, too many points outside the band; atypical reference cycles | cycles excluded as missing; data caveats | cycles the user excluded; histograms: a distribution shape further from the reference than every previous cycle (descriptive, chance 1/(k+1)) |
| `fleet` | the SPC band (median ± 2σ/3σ, the tests' reference) and the per-step spread; points beyond 3σ no test flagged; behaviour groups (systemic strata) | outlying members (persistent, shifted, drifting, transient) | unknown spans, missing / skipped members, members the source marked stale (`state: marked_stale`) | a member with no samples since T (source undetermined; never "left", principle 9); an outlier episode on partial buckets |
| `binding_verdict` | a role with no change against its reference | a changed role and its onset | data caveats per role | a change on data with measurement-system caveats |
| `check_littles_law` | the small-system envelope; windows inside it | transient windows beyond interval and envelope (say "at a load peak" when `phase` is peak) | the measurement interval; a systematic offset; the whole-range discrepancy when consistent or systematic | the whole-range discrepancy when only transient windows carry it (the transients carry their own labels) |

## Reporting each

- **Common cause.** Give the envelope (limits, band, spread) and where now sits in it. The only
  lever is changing the system (capacity, configuration, code). Do not open hypotheses about
  individual points inside the envelope.
- **Special cause.** Give the size, interval, onset interval and scope; open or test hypotheses
  about what was assigned to it; check measurement first if any caveat is present.
- **Measurement system.** Record it as its own finding; qualify every claim that depends on the
  instrument; propose the fix (a gap if a signal is missing).
- **Undetermined.** State both readings and the observation that would separate them (a
  re-fetch after the partial window, a second instrument, a longer baseline, the silent
  member's logs).

## Why the labels matter in triage

Chasing common-cause variation produces false root causes and tampering; ignoring a
measurement-system issue produces confident findings about the instrument rather than the
service. The label decides the next action, so it is never guessed: when an op gives none,
say the source is not stated.
