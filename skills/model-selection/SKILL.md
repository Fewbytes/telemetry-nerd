---
name: model-selection
description: This skill should be used when deciding which model to apply to a symptom before binding or querying anything: "which model fits this", "RED or USE", "should I check Little's law", "is this a request problem or a resource problem", "none of the models fit", or at the start of an investigation once the symptom is stated. Maps symptom to RED, USE or Little's law, and says what each verdict does and does not license, and when to use none of them.
---

# Model selection: RED, USE or Little's law

Pick the model from the symptom, before binding metrics. Mechanics of bindings and verdicts:
`model-views`. The method that uses the pick as a hypothesis: `debugging`.

## Symptom to model

| symptom | model | question it answers | tools needed |
|---|---|---|---|
| requests slow, failing or too few on a service | `RED` | did request rate, error share or latency move, and which first? | `binding_suggest`, `binding_accept`, `binding_verdict` |
| a resource is suspected (CPU, pool, disk, node, queue) | `USE` | is the resource busy, queueing or erroring? | `binding_suggest`, `binding_accept`, `binding_verdict` |
| latency and load disagree, or the cause could be time spent outside the latency timer | Little's law | does in-flight concurrency equal arrival rate times mean latency? | `check_littles_law`, an in-flight gauge |
| one metric misbehaves, no service or resource named | none | what did this one signal do? | `analyze`, `compare_seasonal`, `fleet` |

Rules of thumb:

- A request path is RED, a thing requests wait for is USE. Slow requests usually need both:
  RED on the service, USE on each resource it waits on.
- Little's law is a consistency check on a service that already has a RED reading. It needs a
  `littles_law` binding with the concurrency role filled; with no in-flight gauge, skip it and
  record the gap with `gap_create`. Never derive L.
- Run the model that could refute the leading hypothesis, not the one that confirms it.

## What a verdict licenses

- **RED**: a role changed against a stated reference, with an onset interval and a pattern. It
  licenses "this signal moved". It does not license a cause, an order of causation (only an order
  of detected onsets, and only when intervals do not overlap), or "healthy" for roles that did
  not change.
- **USE**: a utilization or saturation change, or `at_capacity`. It licenses "the resource is
  near its bound while the symptom is present". It does not license "the resource caused the
  symptom": a busy resource can be the usual peak.
- **Little's law**: `consistent`, `L_high` or `L_low` over the range. `consistent` licenses
  trusting the three signals together; `L_high` licenses "time is spent outside the latency
  timer" (queueing before it, stuck requests, latency on a subset). It does not locate where, and
  it is a model check, not a cause.

Every verdict is a model output (principle 16): state the reference and the family-wise alpha,
and write "consistent with", never a bare fact. An absent flag is "no change detected at this
power". Candidate causes go to `hypothesis_create` and are tested like any other.

## When none fits

Use none, and say so, when:

- the system is not request-driven and has no resource with a bound (batch jobs, a single
  gauge, a business metric): use `analyze`, `compare_seasonal` or `fleet` on the signal itself;
- the metrics the roles need are missing: record `gap_create` and report the model as not
  applicable, not as passed;
- the symptom sits inside the seasonal band: the lever is capacity or the system, so a verdict
  against `previous` would only add looks;
- the question is about code, config or one request's path: read the code or a trace, not a model.

A model that fits badly (roles filled by guesses, `join_on` unverified) gives a verdict about the
guesses. Report the fit with the verdict.
