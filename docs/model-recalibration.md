# Model recalibration tracker

Epic `y95h`. User decision 2026-12-24: correctness fixes under principle 19 land now
(09qv.4, 09qv.7, 09qv.8, 09qv.11), and all models are recalibrated after the Rust port, when
the simulations are fast (tn-nullsim: one verdict threshold 17-19x numpy on one thread). This
table lists the known gaps: what a model costs or misses today, measured, and what it needs.
The calibration suite stays the gate: never loosen a bound; a power claim that was rewritten is
a target to restore, not a new normal.

"Needs" is one or more of: **recal** (re-tune thresholds or constants and re-run the sweep),
**scenarios** (new simulator scenarios in `tests/unit/*_sim.py`), **model** (a model change or
a new source of evidence).

## Power given up for correctness (restore)

| Model | Gap, measured | Needs | Card |
|---|---|---|---|
| Verdicts, count roles | Born errors after an all-zero reference: 98% -> 0% special (99.8% insufficient). ~1 -> ~10/h 82% -> 2%; ~3 -> ~15/h 46% -> 28%. Two power tests now assert "typical model flags it". | model, recal | y95h.1 |
| Control chart | Short heavy-tailed or coarse baselines: 1 sigma step t3 (n=120) 41.5% -> 12.5%; lognormal median x2 98.5% -> 14.5%. ~10% of normal baselines fail the marginal check. Labels unchanged (changepoint). | recal | y95h.3, 09qv.32 |
| Held levels (analyze, verdicts, seasonal) | Noiseless step 30/30 reads undetermined (bound 0.23); replicas 3 -> 4 changed but undetermined; seasonal 3 -> 5 18% unusual. | model | y95h.4, 09qv.33 |
| Departure / new_events | Born counter with 16+ judged steps is insufficient on the default 720-step history (needs 74 history steps per judged step). | model | 61zk |
| Departure | A short burst with no history and a short range baseline reads insufficient (now recovered by new_events when a sibling reports). | recal | 7l52, d57k |
| Verdicts | Power low at 1-5 expected reference clusters per window (~3/h -> 9/h). | recal, scenarios | xdjl |
| Excursion | Cautious scan conservative: 10-20 sigma episodes mostly missed. | recal | voj8 |

## False alarms or coverage still open

| Model | Gap, measured | Needs | Card |
|---|---|---|---|
| Departure | Judged D on a >= 360-step baseline is anti-conservative for window-long episodes (k^k/(k+1)^(k+1)). | scenarios, model | y95h.2, 09qv.10 |
| Stability (variance ratio, trend) | 3-8% false alarms on quantised, held and discrete nulls (variance 8.5% on rounded AR(1) phi 0.9 sd 0.5). | recal, scenarios | 09qv.31 |
| Verdicts | Typical model on a sparse reference assumes independence: clustered sparse nulls flag it 7-14% (undetermined, not labelled). | model | wlym |
| Verdicts | Heavy-tailed cluster sizes (Zipf 2.2) flag the errors role 3%. | scenarios | kqzd |
| Noise-model gates | Labels kept at n_eff < 10, KPSS small n, SPC flat-centre fallback. | recal | 09qv.21 |
| Verdicts, seasonal | Now-window coverage, tau = 1 fallback, reference stability, detector power. | scenarios | 09qv.22 |
| Little's law | Offset judged on non-steady or few windows; ci95 covers the labelled drain window ~92% at rho 5 (xfail in test_littles). | model, recal | 09qv.13, mvjm |
| Fleet | Light-tail bar after heavy tails detected; heavy-tail check has no power on small fleets. | model, scenarios | 09qv.14 |
| Spectrum | Significance ignores sampling artifact, local contrast, edge. | model | 09qv.15 |
| Exact level | Counts on a constant non-zero reference; seasonal_dist and fleet constant paths. | model | 09qv.30 |
| Departure, ratios | Ratio departures get no history. | model | d57k, dal4 |

## The port itself

| Item | Needs | Card |
|---|---|---|
| Per-module parity harness (Python vs Rust on the simulators); re-pin seeded tests that differ only by RNG stream | scenarios, recal | y95h.5 |
| Verdict count null: 7200 simulations (NULL_TAIL); fewer sims or a cheaper sampler is a model decision | recal | 69ix.16 |
