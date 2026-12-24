Is now unusual for this time of day / week? Compares the dataset's time range with the
same phase of previous cycles.

cycles: which references to consider, of "previous" (the 4 preceding time ranges: the
non-seasonal baseline), "1d" (same time range on the previous 7 days), "1w" (previous 4
weeks); default all. Each previous cycle is fetched (cached). The reference is chosen by
leave-one-cycle-out error (a more specific cycle must win by 5%) and stated.
tz: IANA timezone for alignment (default UTC): "same hour yesterday" in local time across
DST is 23h/25h back. exclude: local dates (e.g. ["2026-12-25"]) whose cycles to drop
(holidays); missing cycles and atypical ones (t prediction interval) are dropped too,
each listed with its reason.
The band is the median of the kept cycles +- quantiles of leave-one-cycle-out residuals
(the spread ACROSS cycles, never one reference week). Verdict per series: usual |
unusual (direction higher/lower/mixed) | undetermined | insufficient_history (< 3 usable
cycles, or every cycle constant and now differs by blips only). Constant cycles are judged
by the exact level model (`exact_level`: a held change, its size; special cause only
under its cautious bound p_cautious, else undetermined), else from
three detectors at 1% each: level over the time range (ratio vs a t interval with k-1
df), extreme points (Sidak over the time range), share of points outside the band. `ratio.evidence` is
a statistic for finding_create. Refused on raw counters. Draw with show(dataset,
question, mark="seasonal").
Latency (a histogram_quantile series or a query_distribution dataset): never percentiles
across cycles; the histogram is fetched for now and each previous cycle (same local
time range) and compared per cycle: n and share above `threshold` per cycle (exact at a
bucket edge: a requested threshold snaps to the nearest shared edge, stated; default the
edge where the reference's share above is nearest 1%), band = t prediction interval of
the cycles' logit shares; verdict on that share (1%); `shape` = CDF distance per cycle
(descriptive). `share_over.evidence` is a statistic; each cycle lists its dataset, start
and end for show(mark="histogram", windows=[{start, end}]); `draw` gives the calls. No
seasonal panel: show(mark="seasonal") refuses a latency dataset. Summary quantiles (no
histogram) are refused.
Sources (`variation`, `source`): the band = common cause (cycle-to-cycle spread);
unusual = special cause; cycles excluded as missing = measurement system, atypical =
special cause back then, user-excluded = undetermined.
