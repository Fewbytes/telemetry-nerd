Derive a filtered dataset: kind lowpass | highpass | bandpass (Gaussian, zero-phase).

The cutoff is a PERIOD at half power, e.g. "15m" (bandpass: period..period_hi, with
period_hi >= 4 x period). It must lie between 2 x step (Nyquist) and half the range.
lowpass: trend, capacity, sustained shifts: smooths scrape jitter; NEVER use it to look
for spikes (it erases them). highpass: removes the slow baseline/diurnal part to expose
spikes, bursts and steps. bandpass: isolate a periodicity found by spectrum.
reason: ONE line (<= 160 chars) shown on the panel; state why this filter answers the
question. Gaps split the series (nothing is interpolated); points within 3 sigma of a gap
or the range edge are flagged and dashed. Refused on percentile series, distributions
and raw counters; not applicable (condition mergeable_over_time) to ratios, max/min and
unknown-kind expressions: a smoothed ratio is a mean of ratios, a smoothed maximum no
maximum (filter the numerator and denominator, or the level, instead). Returns {dataset, summary}; `show` the dataset: the panel offers
filtered / raw (and overlay or removed part) and the user can switch at any time.
A filter is a compute feature: calling it is the opt-in; with no compute server attached
it fails with compute_unavailable.
