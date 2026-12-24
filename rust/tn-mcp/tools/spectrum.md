Which periods does a time series contain (cron, GC, retries, diurnal cycles)?

Lomb-Scargle on the dataset's buckets: nothing is interpolated across gaps, a linear
trend is removed first. Returns the top peaks per series with period, an interval (the
half-power width, never finer than 1/range), power, fap (white-noise false-alarm
probability), fap_red_noise (against an AR(1) background fitted to what trend / level
shifts leave, stronger confirmed peaks removed first), local_ratio and `significant`
(fap < 1% AND power >= 10x its neighbourhood AND fap_red_noise < 1%: AR(1) wandering and
level steps are not periods).
Report only significant peaks; significant peaks carry an `evidence` statistic for
finding_create. `limits` states what cannot be seen: periods shorter than 2 x step and
longer than half the range. Caveats: red_noise (long periods look more significant than
they are), sampling_artifact (periodic gaps, not the signal), coarsened (merged by the
dataset's merge kind; `conditions` lists mergeable_over_time), gaps. Not applicable
(condition mergeable_over_time, with a shorter-range or coarser-step hint) when a range
over 4096 steps holds a ratio, unknown-kind or percentile expression: those are never
averaged. Refused with a hint on percentile series, distributions and raw counters (use a rate).
Draw it with show(mark="spectrum"), or show(mark="spectrogram", segment=...) for periods
that appear or disappear over time.
