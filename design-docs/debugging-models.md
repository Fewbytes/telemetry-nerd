# Debugging models beyond RED, USE and Little's law: research note

Card `telemetry-nerd-5iay.4` (king, 2026-12-02: start from RED, USE and Little's law). Research
only: nothing here is built, and the recommendation is a proposal until the king confirms it.

## 1. Baseline and selection criteria

`skills/model-selection` already maps symptom to RED, USE or Little's law, and says what each verdict
licenses. Those three answer: did the request signals move (RED), is a resource busy, queueing or
erroring (USE), do concurrency, rate and latency agree (Little's law). They leave gaps:

- they say *that* a signal moved, not *which slice* of traffic moved;
- they say a resource is busy, not whether the system is *past its knee*;
- they say nothing about *what changed* in the world (deploy, config, flag) at the onset;
- they say nothing about *how much budget* a symptom costs, which sets urgency.

A candidate is worth adding only if it meets all of these:

1. It has a symptom that selects it which the existing three do not already select.
2. It runs on data the line already has (metrics in a workspace, plus events where stated).
3. Its verdict is a model output (principle 16), with a stated reference, and it licenses a
   narrower claim than "cause".
4. It can reuse the binding/verdict machinery (`binding_suggest`, `binding_accept`,
   `binding_verdict`) or `analyze`, rather than needing a new store.

## 2. Candidates

Cost scale: **S** = a skill plus use of existing tools; **M** = one new verdict tool over existing
data; **L** = new data source or new store.

### 2.1 Stratified decomposition (by label)

- **Question:** is the aggregate move uniform, or carried by one label value (region, version,
  endpoint, tenant)? Guards against Simpson's paradox, where the aggregate hides or reverses what
  every slice shows.
- **Selecting symptom:** a RED role moved and the metric carries labels; "only some users"; an
  aggregate that looks flat while complaints exist; a mix shift after a rollout.
- **Data:** the same metric split by one or two labels, with a reference window. Needs label
  cardinality that fits (`group_summary`, `fleet` already handle grouped series).
- **Licenses:** "the move is concentrated in slice X (share of the change, with interval)". Does
  not license that X is the cause, only that the search can narrow to X. A flat per-slice picture
  with a moved aggregate licenses "mix shift", not a slowdown.
- **Cost:** S to M. `fleet` and `group_summary` exist; the model adds the contribution
  arithmetic (share of delta per slice, and a rate-versus-mix split) and a verdict shape.

### 2.2 Change-event alignment

- **Question:** did something change at the onset: deploy, config push, flag flip, scale event,
  dependency release?
- **Selecting symptom:** a clean onset (RED reports an onset interval) with no resource explanation;
  "it started yesterday"; a step rather than a drift.
- **Data:** an event stream with timestamps and a scope (service, version). Metrics alone are not
  enough. Sources: deploy markers, annotations, Kubernetes events, a git or CI feed.
- **Licenses:** "an event of kind K falls inside the onset interval" (temporal coincidence), and,
  with a control group untouched by the event, a difference-in-differences estimate. Does not
  license cause: coincidence is the weakest tie, and an absent event feed is "not checked", not
  "nothing changed".
- **Cost:** L for the feed (a new source type and its semantics), S once events exist. Without a
  feed the model degrades to the agent asking the user, recorded with `gap_create`.

### 2.3 Saturation curve (knee finding)

- **Question:** is latency a convex function of load here, and where is the knee? Is the system
  now past it, so that small load changes explain large latency changes?
- **Selecting symptom:** latency worsens with load; USE shows a resource high but not at its bound;
  tail latency grows faster than throughput; "slow at peak only".
- **Data:** latency (or queue length) against throughput or utilization over a range wide enough to
  span low and high load, such as days of data. Needs enough points near the knee.
- **Licenses:** "the observed relationship is consistent with a queueing curve with knee near X; the
  current operating point is Y% of it". Supports a capacity or headroom claim. Does not license
  which resource sets the knee (USE does that), and says nothing when the load range is narrow.
- **Cost:** M. A fit over two existing series, with an explicit "range too narrow" refusal.
  Adjacent: the Universal Scalability Law adds a coherence term for contention; it needs more
  points and is a later refinement, not a first cut.

### 2.4 Lagged dependency propagation

- **Question:** among related services or resources, which moved first and by how much lag, so
  which is upstream of which?
- **Selecting symptom:** several services degrade together; an alert storm; "everything is slow".
- **Data:** the same signal over several components, a known or suspected dependency list, and a
  sampling interval finer than the expected lag.
- **Licenses:** "component A's onset precedes B's by L, intervals not overlapping" (this is what
  RED already licenses per service) plus a lagged cross-correlation. Correlation at a lag is
  consistent with propagation and equally with a shared cause or a shared schedule. Does not
  license direction without the dependency list.
- **Cost:** M. Onset ordering exists in RED; the new part is the cross-component view and a
  dependency input. Most of the value is the dependency list, which is a catalog concern.

### 2.5 SLO burn rate

- **Question:** at the current error or latency rate, how fast is the error budget being spent, over
  short and long windows together?
- **Selecting symptom:** "is this worth waking someone"; a small but sustained degradation; deciding
  the order of several symptoms.
- **Data:** a good/total event ratio and an SLO target; two windows (for example 5m and 1h).
- **Licenses:** a severity and urgency statement ("burning budget at Nx the allowed rate"). It is
  triage, not diagnosis: it says nothing about cause and adds no hypothesis. Needs a user-supplied
  target; guessing one is not allowed.
- **Cost:** S to M. Arithmetic over an existing ratio, but it belongs to triage (`skills/triage`)
  more than debugging.

### 2.6 Distribution shift (quantile and histogram comparison)

- **Question:** did the latency distribution change shape (a new slow mode, a fatter tail) rather
  than shift as a whole? A mean or one quantile can hide a bimodal change.
- **Selecting symptom:** p99 moved and p50 did not, or the reverse; Little's law reports `L_high`
  (time outside the timer) and the cause is a subset of requests.
- **Data:** histogram buckets or enough quantiles, per window, before and after.
- **Licenses:** "a mass of requests moved to a slower bucket range, share S". Does not license
  which requests; combine with 2.1 for that.
- **Cost:** M. Needs bucket data; fits only histogram-typed sources.

### 2.7 Statistical process control

Excluded by `ui-layer-and-compute-server.md` 4.2, and this note does not argue otherwise. The
change-onset detection RED relies on already covers the case SPC is usually cited for. SPC would
add control limits for a stable process; the debugging cases above start from a symptom already
seen, so a limit chart adds no discrimination. Revisit only if the compute server's own spec
takes SPC on.

### 2.8 Considered and not carried forward

- **Four golden signals:** latency, traffic, errors, saturation is RED plus the saturation half of
  USE. A fourth model name would only duplicate `model-selection` rows.
- **Utilization law and M/M/1 formulas as a check:** subsumed by 2.3 once measured, and brittle as a
  closed-form assumption on real traffic.
- **Granger causality and similar causal tests:** the data are short, autocorrelated and confounded
  by schedules; the verdict could not honestly license more than 2.4's lagged correlation.

## 3. Summary

| model | question | selecting symptom | extra data | licenses | cost |
|---|---|---|---|---|---|
| stratified decomposition | which slice carries the move? | "some users", flat aggregate, mix shift | labels on the metric | move concentrated in slice X | S to M |
| change-event alignment | what changed at the onset? | clean step, no resource story | event feed | coincidence, or a diff-in-diff estimate | L (feed), then S |
| saturation curve | is it past the knee? | slow at peak, tail grows with load | wide load range | operating point against fitted knee | M |
| lagged propagation | which component moved first? | many services degrade | dependency list | ordered onsets with lag | M |
| SLO burn rate | how urgent? | "worth paging?" | SLO target | severity, not cause | S to M |
| distribution shift | did the shape change? | p99 moves, p50 does not | histograms | mass moved to slower buckets | M |

## 4. Recommendation: what to add first

1. **Stratified decomposition.** It meets every criterion in section 1 with the least new
   machinery: the data and grouping tools exist, the verdict is narrow and honest, and it covers a
   symptom ("only some users") that the three baseline models cannot select and an agent otherwise
   investigates by hand. It also makes RED's "which signal moved" actionable. Start as an
   addition to `skills/model-selection` and a verdict over `fleet` groups, with no new store.
2. **Saturation curve.** It is the natural partner of USE and Little's law: USE says busy,
   Little's law says time is outside the timer, and the curve says whether load growth alone
   explains it. One new verdict over two existing series, with a "range too narrow" refusal.
3. **Change-event alignment, after an event source exists.** Highest diagnostic value in practice
   (most onsets are changes), but it needs a source the line lacks. File the source as its own card
   first; until then the skill tells the agent to ask for the change history and record a gap.

Defer lagged propagation until the catalog carries a dependency list, and fold SLO burn rate into
triage, not debugging. Keep SPC excluded.

Every added model follows the template in `skills/model-selection`: question, selecting symptom,
data needed, what the verdict licenses and does not, and a "none fits" exit. A new model is added
to the symptom table only together with a test that its tools are registered.
