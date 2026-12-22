---
theme: default
title: "Telemetry Nerd: a power tool for power telemetry users"
info: |
  DevOpsDays Tel Aviv 2026 — 90-minute hands-on session.
  Open-source investigation workspace where you and Claude work through
  your telemetry together, from any source you can reach.
author: Avishai Ish-Shalom
colorSchema: light
highlighter: shiki
lineNumbers: false
transition: slide-left
mdc: true
fonts:
  sans: Inter
  mono: JetBrains Mono
class: text-center
---

<img src="/logo.svg" alt="Telemetry Nerd logo" class="mx-auto w-36 mb-2" />

# Telemetry Nerd

### a power tool for power telemetry users

<div class="pt-8 opacity-80">
Avishai Ish-Shalom · DevOpsDays Tel Aviv 2026 · hands-on, 90 min
</div>

<div class="pt-6 text-sm flex items-center justify-center gap-6">
<img src="/qr/prereqs.svg" alt="QR code: PREREQS.md on GitHub" class="w-28" />
<div class="text-left">

Setup while we wait:<br>**github.com/Fewbytes/telemetry-nerd** → `docs/intro-presentation/PREREQS.md`

</div>
</div>

<!--
Doors open: this slide stays up. Helpers walk the room checking installs.
-->

---
layout: section
---

# Part 1
## Why I built this

---

# The model read the numbers. Did it see the data?

<img src="/anscombe.png" class="rounded shadow w-full" />

All four: mean x = 9, mean y = 7.5, variance 11 and 4.1, correlation 0.82, fit y = 3 + 0.5x.
**One summary, four different stories.**

<!--
Anscombe's quartet (1973). Regenerate: uv run docs/intro-presentation/data/make_anscombe.py
An agent that "reads the metrics" usually reads summaries: means, maxes, a p99. Ask the room which
one is "normal". Only II and I are even the same kind of relationship; IV is one point.
-->

---

# Why charts matter more in the LLM age

- **Charts are a highly expressive language.** A picture is worth a thousand words, and a thousand rows.
- **Agents need to talk to you about data.** A paragraph can't carry a distribution; a chart is the medium you both read.
- **Charts encode ways of looking.** A timeline, a histogram and a CDF ask different questions of the same numbers. Picking the chart is picking how to think.
- **We want definitive answers. Reality isn't definitive.** "The peak" depends on the window, the step and the aggregation. A chart shows the spread that a single answer hides.

<!--
Peak example, Lie #1: checkout-7 saturates at 100% for 40 s every ~3 h; on the 7-day panel the same data peaks as a 5% bump.
Also worth saying if time allows: the model reasons over statistics (bulk data never fits in context),
your eye catches gaps, modes and tails; a chart is the cheapest audit of a claim; agents make charts
faster than anyone tunes them, so defaults must be correct. Bridge to Telemetry Nerd: every finding
cites a panel, and the panel states n, missing and scope.
-->

---
layout: center
class: text-center
---

# Your dashboards are lying to you

### …and nothing on screen says so.

<!--
Not maliciously. Every one of these lies is a sensible default somebody picked to make a pretty chart.
-->

---

# Follow along

Open the workshop page on your laptop: dashboards, data source URLs, copy-paste prompts.

<div class="text-3xl py-6 text-center">

**[tn-workshop.fewbytes.com](https://tn-workshop.fewbytes.com)**

<img src="/qr/workshop.svg" alt="QR code: tn-workshop.fewbytes.com" class="mx-auto w-32 mt-3" />

</div>

- A synthetic web shop: `frontend`, `checkout`, `payment`, `cart`, 30 pods, 14 days of history plus live data
- Every misleading pattern in it was **planted on purpose**, and we know the right answer
- For each lie: first the conventional panel, then the same question in Telemetry Nerd

<!--
Everything there is read-only and needs no login: Grafana at /grafana, Kibana at /kibana, Prometheus API at /vm,
Elasticsearch at /es. Torn down after the workshop.
Local fallback for people with bad Wi-Fi: `podman-compose --profile local up -d` in deploy/workshop → http://127.0.0.1:8088
-->

---
layout: two-cols-header
---

# Lie #1: averaged rollups erase the spike

<div class="text-sm opacity-80">Grafana → <a href="https://tn-workshop.fewbytes.com/grafana/d/lie-1-cpu-rollup"><b>Lie 1 · Checkout CPU, 7 days</b></a> · <code>checkout-7</code></div>

::left::

**Conventional**

<a href="https://tn-workshop.fewbytes.com/grafana/d/lie-1-cpu-rollup" target="_blank"><img src="/lies/lie-1-cpu-rollup.png" alt="Grafana: checkout CPU over 7 days, auto step" class="rounded border mr-4" /></a>

The spikes are there, but the legend says **max 31%** of the CPU limit. `checkout-7` hit **100%** for 40 s, 56 times this week: at a 7-day step each point averages ~10 minutes.

::right::

**Telemetry Nerd**

<img src="/lies/lie-1-tn.png" alt="Telemetry Nerd: checkout-7 CPU with min/max envelope reaching the limit" class="rounded border ml-4 max-h-64" />
<div class="text-xs opacity-70 ml-4 pt-1">Same 7 days, same 30 min buckets: the mean line plus the min–max envelope. Every spike stands out at 70–100% of the limit.</div>

> Show checkout-7 CPU for the last 7 days. Did it ever saturate?

<!--
Ground truth (truth.json): checkout-7 saturates (100% of its 1-core limit) for 40 s every 3 h, at 01:00:05, 04:00:05, 07:00:05, 10:00:05 UTC, ...:
one fires at 10:00:05 UTC = 12:00:05 Tel Aviv, as the session starts. About 112 times in 14 days.
The lie is the height, not whether the spikes are visible: "plenty of headroom" vs throttled. TN's envelope (rate over 1 min at the 15 s
series interval) peaks at ~73% for a 40 s saturation; the Grafana panel's legend Max says ~28-31%. Verified by tests/integration/test_workshop_lies_vm.py.
Ask the room: who sees a spike in Grafana? Then zoom Grafana to 1h around one: it's there.
-->

---
layout: two-cols-header
---

# Lie #2: the dead pod that vanished

<div class="text-sm opacity-80">Grafana → <a href="https://tn-workshop.fewbytes.com/grafana/d/lie-2-dead-pod?from=1797681600000&to=1797699600000"><b>Lie 2 · Payment latency by service</b></a> · <code>avg by (service)</code></div>

::left::

**Conventional**

<a href="https://tn-workshop.fewbytes.com/grafana/d/lie-2-dead-pod?from=1797681600000&to=1797699600000" target="_blank"><img src="/lies/lie-2-dead-pod.png" alt="Grafana: payment latency avg by service, 2026-12-19 12:00-17:00 UTC" class="rounded border mr-4" /></a>

`payment-3`'s exporter died for 38 minutes. The average just drops it, and the line doesn't move: a dead exporter looks like a calm system.

::right::

**Telemetry Nerd**

<img src="/lies/lie-2-tn.png" alt="Telemetry Nerd: payment fleet, member by time, with silent spans" class="rounded border ml-4 max-h-64" />
<div class="text-xs opacity-70 ml-4 pt-1">Fleet, one row per pod: the dotted spans are <code>payment-3</code> silent while alive (38 min, then 10 min every hour). &ldquo;1 of 6 members did not report.&rdquo;</div>

> Is every payment pod reporting? Show me the fleet on 2026-12-19, 12:00-17:00 UTC.

<!--
Ground truth: payment-3's exporter dead 2026-12-19 14:03–14:41 UTC (the slide's link), plus 10 min every hour at :45–:55 UTC.
TN's fleet says "1 of 6 members (pod=payment-3) did not report"; the Grafana average has a value at every step. Missing data is information.
-->

---
layout: two-cols-header
---

# Lie #3: the autoscaled outage

<div class="text-sm opacity-80">Grafana → <a href="https://tn-workshop.fewbytes.com/grafana/d/lie-3-autoscale"><b>Lie 3 · Frontend error ratio</b></a></div>

::left::

**Conventional**

<a href="https://tn-workshop.fewbytes.com/grafana/d/lie-3-autoscale" target="_blank"><img src="/lies/lie-3-autoscale.png" alt="Grafana: frontend error ratio, autoscaled y-axis" class="rounded border mr-4" /></a>

The y-axis runs from min to max of what's visible. 0.20% → 0.21% fills the panel.

::right::

**Telemetry Nerd**

<img src="/lies/lie-3-tn.png" alt="Telemetry Nerd: frontend error ratio drawn from zero with its envelope" class="rounded border ml-4 max-h-64" />
<div class="text-xs opacity-70 ml-4 pt-1">Drawn from zero, against the 30-day normal range (0.185–0.221%): a 5% relative step inside the noise.</div>

> Did the frontend error ratio change today? Is it more than noise?

<!--
Ground truth: step from 0.20% to 0.21% on 2026-12-17 00:00 UTC; the hourly ratio wanders 0.18–0.23% on either side, so the step is inside the noise.
-->

---

# Lie #4: the "p99" panel

<div class="text-sm opacity-80">Grafana → <a href="https://tn-workshop.fewbytes.com/grafana/d/lie-4-p99-of-p99s"><b>Lie 4 · Checkout p99 latency</b></a> · the panel on almost every service dashboard</div>

<div class="grid grid-cols-[3fr_2fr] gap-4 pt-2">
<div class="text-sm">

```sql
avg by (service) (
  histogram_quantile(0.99,
    rate(http_server_request_duration_seconds_bucket[5m])))
```

- **Mean of per-pod p99s.** `checkout-11` serves 2% of traffic and counts as much as a pod serving 15%. The result is nobody's p99.
- **Every time step weighs the same.** A quiet 3 a.m. step with 40 requests moves the line as much as the peak-hour step with 40 000.
- **Interpolated inside a bucket.** `histogram_quantile` draws a straight line between `le` edges, so a p99 of `0.287` s from buckets `0.25` and `0.5` is false precision.
- **No sample count.** A p99 over 50 requests is the second-slowest request, and the panel doesn't tell you.

</div>
<div>

<a href="https://tn-workshop.fewbytes.com/grafana/d/lie-4-p99-of-p99s" target="_blank"><img src="/lies/lie-4-p99-of-p99s.png" alt="Grafana: checkout p99 as a mean of per-pod p99s, 24 hours" class="rounded border max-h-36" /></a>
<div class="text-xs opacity-70 pt-1 pb-2">Grafana: mean of pod p99s, ~2.8 s</div>

<img src="/lies/lie-4-tn.png" alt="Telemetry Nerd: heatmap of the merged checkout latency histogram" class="rounded border max-h-44" />
<div class="text-xs opacity-70 pt-1">Telemetry Nerd: the merged histogram as a heatmap. The slow population is a band at 1–10 s; the merged p99 is a bucket, [1 s, 2.5 s] between incidents, never a made-up 2.87.</div>

</div>
</div>

<!--
Ask the room: who has this panel? (Everyone.) Who has alerted on it? (Most.)
Planted: checkout-11 ×4 slower, 2% of traffic, plus a 3% slow path (×10) on every checkout pod.
Between incidents: true p99 2.18 s; TN's merged p99 bucket [1 s, 2.5 s]; Grafana's mean of pod p99s ~2.8 s (+30%, outside the bucket).
During an incident (:20–:32 UTC) everything shifts up: payment ×3 adds to every checkout request.
-->

---

# How wrong? Nearly 70%

<div class="grid grid-cols-2 gap-8 pt-2">
<div>

**A production example** (Hartmann, *Latency SLOs Done Right*, SREcon19)

| | p90 |
|---|---|
| Mean of 24 hourly p90s | 60.3 ms |
| True p90 of the merged 811k requests | **35.8 ms** |
| Error | **68.5%** |

Quiet hours (25–600 requests, wide spread) count as much as peak hours (35–98k).

</div>
<div>

**The Nerd Shop, right now**

| | p99 |
|---|---|
| Grafana panel (mean of pod p99s) | ~2.8 s |
| Merged histogram | in **[1 s, 2.5 s]** (true: 2.18 s) |
| Error | **+30%**, outside the bucket |

Open the Grafana panel and see for yourself. You'll compute these in Lab 3.

</div>
</div>

<!--
Nerd Shop numbers: a quiet 40 min between incidents (tests/integration/test_workshop_lies_vm.py, lie 4). The true p99 is the
analytic mixture of the planted distributions; TN's bucket holds it, the Grafana panel does not.
The error can go either way: here the slow low-traffic pod inflates the mean.
-->

---
layout: two-cols-header
---

# Lie #5: the average hides the tail

<div class="text-sm opacity-80">Kibana → <a href="https://tn-workshop.fewbytes.com/kibana/app/dashboards#/view/lie-5-average-hides-tail"><b>Lie 5 · Checkout latency from access logs</b></a> · Lens, hand-built</div>

::left::

**Conventional**

<a href="https://tn-workshop.fewbytes.com/kibana/app/dashboards#/view/lie-5-average-hides-tail" target="_blank"><img src="/lies/lie-5-average-hides-tail.png" alt="Kibana Lens: average duration_ms for checkout, 3 days" class="rounded border mr-4" /></a>

Average ~300 ms, flat. 3% of requests take a slow path: p97 is 1.2 s, p99 2.5 s. The average barely notices.

::right::

**Telemetry Nerd**

<img src="/lies/lie-5-tn.png" alt="Telemetry Nerd: CCDF of checkout latency from the access logs" class="rounded border ml-4 max-h-64" />
<div class="text-xs opacity-70 ml-4 pt-1">CCDF of the same 3 days, log–log: 10% of requests over ~500 ms, 1% over ~2.5 s. The tail the average averages away.</div>

> From the access logs: what does checkout latency look like? Is it one population?

<!--
Verify Kibana's current defaults actually mislead here (spec §4); otherwise call it "the panel people build".
-->

---

# Now hand those charts to an AI agent

- It inherits **every** mistake
- …and reports them **with total confidence**
- "Root cause: payment service latency spike." (It was a scrape gap.)

<div class="pt-6">

| Dashboards | Investigation |
|---|---|
| Known questions | New question every few minutes |
| Glanceable, pretty | Correct, explicit about what it doesn't know |
| One chart, many viewers | Many charts, one chain of reasoning |

</div>

---

# Built for glancing, not for digging

<div class="grid grid-cols-2 gap-8 pt-2">
<div>

**Grafana and Kibana are good at**

- known questions, asked every day
- a shared screen on the wall
- alerting on a line you already trust

</div>
<div>

**An LLM makes deep, ad-hoc analysis cheap**

- forty questions in an hour, each needing a new chart
- statistics, not just queries: distributions, baselines, fleet comparisons, significance
- metrics, logs and context from several sources, side by side
- …but a dashboard is one hand-edited query per panel, and the agent can't see the panel

</div>
</div>

---

# Power tools and knowledge, for everyone

<div class="grid grid-cols-2 gap-8 pt-2">
<div>

**Knowledge only a few people have**

- which statistics merge, and that percentiles don't
- Little's law, RED, USE
- how many false alarms a threshold buys
- what a metric actually measures: unit, type, bounds

</div>
<div>

**Put it where everyone gets it**

- **in code:** validators that refuse a wrong chart
- **in skills:** methods Claude follows (debugging, triage, charting)
- **in the catalog:** what each metric means, with where that came from
- **in the open:** knowledge packs for your exporters, from your team

</div>
</div>

<!--
Why I built this: the telemetry nerd in the room shouldn't be the bottleneck for every investigation.
-->

---

# Telemetry Nerd

An open-source **investigation workspace** where you and Claude work through **whatever telemetry
you can get at**, together.

<div class="grid grid-cols-5 gap-4">
<div class="col-span-3">

```mermaid
flowchart LR
  you([You]) <--> ui[Browser workspace<br/>127.0.0.1:7070]
  you <--> claude[Claude Code]
  claude <-->|MCP tools| tn[Telemetry Nerd daemon]
  ui <-->|HTTP| tn
  tn --> cat[(Metric catalog)]
  tn --> ws[(Panels, hypotheses,<br/>findings)]
  tn --> src[(Data sources)]
  claude -.->|CSV / tables from<br/>other MCPs, files, APIs| tn
```

</div>
<div class="col-span-2 text-sm">

**Sources**

- Prometheus, VictoriaMetrics, Thanos, Mimir
- Elasticsearch / OpenSearch (Kibana discovery)
- Any of these behind your **Grafana**
- OAuth2, bearer, basic, API key, SigV4

**Anything else**

- Claude pulls data from another MCP server, a file or an API and hands it over as **CSV**, which is drawn with the same rules

</div>
</div>

Bulk data never enters Claude's context: Claude gets statistics, the browser gets the series.

---

# Telemetry Nerd, bit by bit

| | Piece | You'll try it in |
|---|---|---|
| 1 | **Charts workspace:** draw any data honestly, starting with files on your laptop | Lab 1 |
| 2 | **Catalog and remote sources:** connect Prometheus, Elasticsearch, Grafana; learn what metrics mean | Lab 2 |
| 3 | **Software metrics and logs:** latency, errors, fleets; the lies from Part 1, caught | Lab 3 |
| 4 | **The analytics server:** models and heavy computation, when you ask for them | Lab 4 |

<div class="pt-4 text-sm opacity-80">

Designed so each piece works without the next: charts without a catalog, everything without the analytics server (the split lands in v0.2.0).

</div>

<!--
The split into a UI layer, optional catalog and optional analytics server is epic t2e5 (v0.2.0).
Today the analytics run inside the daemon; say "comes as a separate opt-in process in v0.2.0", don't demo the split.
-->

---
layout: section
---

# Setup check

---
zoom: 0.9
---

# Setup check

<img src="/qr/workshop.svg" alt="QR code: tn-workshop.fewbytes.com (copy buttons for every command)" class="absolute top-8 right-12 w-24" />

Done at home (`PREREQS.md`)? Verify. Copy buttons: **tn-workshop.fewbytes.com**

```bash
telemetry-nerd --help                          # or: docker ps | grep telemetry-nerd
claude --version
```

In Claude Code:

<div class="grid grid-cols-2 gap-4">

```
/plugin marketplace add Fewbytes/telemetry-nerd
```

```
/plugin install telemetry-nerd@telemetry-nerd
```

</div>

<div class="text-xs opacity-70 -mt-2">Paste them one at a time: Claude Code rejects both in one paste. Then restart it:</div>

```bash
claude --dangerously-load-development-channels server:telemetry-nerd
```

Then ask Claude:

> Is Telemetry Nerd running? Give me the workspace URL.

Open **http://127.0.0.1:7070**. You should see an empty workspace.

<div class="pt-2 text-sm opacity-80">

No install? Pair with a neighbour, or run the container (command on the workshop page).

</div>

<!--
Helpers: most common failures — uv not on PATH, plugin added but Claude Code not restarted,
port 7070 taken, corporate proxy blocking the workshop domain.
Fallback when Wi-Fi can't reach the hosted box: `just workshop-up` (local VM + Grafana, no Kibana), then "connect to devopsdays at http://127.0.0.1:3000".
-->

---
layout: section
---

# Charts workspace
## Lab 1 · plot local data

---

# Claude has numbers. Now draw them right.

Not every chart is an investigation. Often Claude already **holds** the data:

<div class="grid grid-cols-2 gap-8 pt-2">
<div>

**Where it comes from**

- a CSV or spreadsheet on your laptop
- another MCP server: GitHub, a database, Sentry, your billing API…
- a computation Claude just ran
- a table pasted into the conversation

</div>
<div>

**What you ask for**

| Question | Drawn as |
|---|---|
| How does it move over time? | line |
| What shape is the sample? | histogram, ECDF |
| Do two samples differ, and where? | QQ plot |
| How heavy is the tail? | CCDF, quantile curve |
| How big is each category? | bar, grouped bar |
| A matrix of values | heatmap |

</div>
</div>

<!--
Tools: plot_data / plot_csv (skill: plot-mode). Nothing is queried; the panel is fixed data.
-->

---

# Same rules, any data

- **Every chart answers a stated question.** `question` is required.
- **Missing is missing.** Empty cells are gaps in lines, and are dropped *and counted* in distributions. Never zero.
- **Honest bars:** zero baseline, sorted, never truncated, never log.
- **No pie charts.** No donuts, no 3-D, no override. Parts of a whole become bars with the total stated.
- **Provenance on the panel:** "supplied by Claude", with the unit marked as Claude's.
- **Not a source.** Plot mode says what Claude handed over, not what your systems measured. Findings about a source cite queried data.

<!--
Principles 3 (correct over conventional), 5 (every graph answers a question), 8 (labelled with its source), 11 (missing data).
TODO(bead): refusing plot-mode panels as finding evidence is not enforced in code yet; until it is, don't claim it on stage.
-->

---

# Lab 1 — plot anything, on the Charts page

Data on your laptop: `docs/intro-presentation/data/release-latency.csv` and the **workshop data pack**: NYC taxi trips, Israeli road accidents and census.

1. > Read release-latency.csv. Did v1.5 get slower than v1.4? Show me on the Charts page, don't summarise.

2. > From the NYC taxi trips, compare trip durations on weekdays and weekends. Where do they differ?

3. > From the census statistical areas, show me the distribution of median age. One population or several?

4. > Make me a pie chart of taxi trips by borough. (Watch what happens.)

<div class="grid grid-cols-2 gap-6 pt-2">
<div>

**Done when**

- You saw the release difference **in the tail**, not the median, drawn as QQ, ECDF or CCDF
- You know which rows were dropped (missing, negative or multi-day trips) and that they were counted, not zeroed

</div>
<div>

**Stretch**

Got another MCP connected (GitHub, Postgres, Linear…)? Pull something from it and plot it.

</div>
</div>

<!--
Charts page: show/plot_data/plot_csv with target="charts" keep ad-hoc graphs out of the investigation.
Bulk data: Claude computes locally (python/duckdb) and hands over samples or aggregates. plot_csv is capped
at 5 MB and the CSV passes through Claude's context; a local-file adapter is on the v0.2.0 list.
Release CSV answer key: same median (~80 ms); v1.5 has 4% on a slow path (~900 ms) vs 0.5% in v1.4;
23 empty v1.5 cells dropped and counted. The pie request is refused (refused_form) and comes back as bars.
Taxi Oct 2026: 4.37M trips, median duration 15.6 min; 0-minute and 6.8-day trips, negative fares, 30% null
passenger_count. TODO: ship the data pack (workshop/ is local, not in git) and verify answer keys for 2-3.
-->

---
layout: section
---

# Catalog and remote sources
## Lab 2 · connect and learn

---

# Lab 2 — connect and learn

Our data: the **Nerd Shop**, behind the workshop Grafana. Telemetry Nerd reads VictoriaMetrics and Elasticsearch through Grafana's datasource proxy.

<div class="grid grid-cols-2 gap-6 pt-2">
<div>

**Ask Claude**

> Connect to devopsdays and devopsdays-logs and learn the sources.

> What does the catalog know about `http_server_request_duration_seconds`? Where did each fact come from?

> Find a metric whose unit or type you're unsure of and show me the claims about it.

</div>
<div>

**Done when**

- Both sources show as `live` (metrics: VictoriaMetrics; logs: Elasticsearch, both through Grafana)
- You can name one metric's **type, unit, additivity**
- You saw where a fact came from (metadata, knowledge pack, inferred) and its **confidence**

**Stretch**

> That metric is actually in seconds, not ms — record that.

Watch your claim outrank the inferred one.

</div>
</div>

<!--
Expected: source_connect(name="devopsdays") and (name="devopsdays-logs") from the registry, no URL needed.
Bad Wi-Fi / local fallback (just workshop-up): "connect to devopsdays at http://127.0.0.1:8088/grafana" (metrics only, no logs).
http_server_request_duration_seconds: histogram, unit seconds (from the exporter's UNIT line), counts additive, a percentile never is.
http_server_active_requests: gauge, in-flight (concurrency), additive across pods.
-->

---

# What just happened: the catalog

An **autolearned catalog**: per metric, its type, unit, bounds, additivity and role.

<div class="grid grid-cols-2 gap-8 pt-2">
<div>

Built from:

- source metadata (TYPE / HELP / UNIT)
- exporter knowledge packs (OTel semconv, node, KSM, …)
- your repo's code and dashboards
- **you** (and you outrank everything)

</div>
<div>

So that:

- counters become rates
- ratios sit on 0 to 1
- usage is drawn against its limits
- every fact carries **origin and confidence**

</div>
</div>

---
layout: section
---

# Software metrics and logs
## Debugging basics + Lab 3

---

# The loop

```mermaid
flowchart LR
  s["1 · Symptom<br/>as a true/false check"] --> m["2 · Model<br/>parts, paths, premises"]
  m --> h["3 · Hypotheses<br/>at least two, falsifiable"]
  h --> t["4 · Test<br/>predict before you look"]
  t --> r["5 · Reconstruct<br/>explains it all?"]
  r -->|residual, surprise| m
  r -->|narrowed| s
```

<div class="grid grid-cols-2 gap-6 pt-4 text-sm">
<div>

- **Symptom:** "`POST /checkout` p99 > 1 s for 5% of requests, all regions, since 10:20", not "checkout is slow"
- **Model:** components, queues, timeouts, retries. Mark each premise **checked** or **assumed**

</div>
<div>

- **Test:** write the result that would **refute** it first. Prefer tests that split two theories
- **Reconstruct:** onset, scope, shape, why it didn't recover. Anything left over: the theory is incomplete

</div>
</div>

<!--
From the debugging skill (plugins/debugging). Lab 3 asks for a hypothesis before looking: that's step 3.
-->

---

# How we fool ourselves

<div class="grid grid-cols-2 gap-6">
<div>

**Reasoning traps**

- **Pattern match:** it looks like last week's outage, so it is
- **Anchoring:** every new chart gets bent to fit theory #1
- **Restart = fix:** the symptom went away; the cause didn't
- **Over-claiming:** "X is the root cause" when you showed "removing X removes the symptom"

</div>
<div>

**Data traps**

- **Base rate:** errors and outliers exist when healthy too. Compare with a baseline
- **Co-movement:** in an incident everything moves together. Ordering is a finding, causation a hypothesis
- **Missing ≠ zero:** a gap is not a dip

</div>
</div>

<!--
LLMs do every one of these, faster. The tool's job is to make them hard: hypotheses before findings,
findings need evidence and scope, "root cause" is refused.
-->

---

# Free tests and an honest report

<div class="grid grid-cols-2 gap-6">
<div>

**Invariants cost nothing to check**

- Little's law: in-flight = arrival rate × latency
- Conservation: in = out + queued + dropped
- Counts that must match across layers

A mismatch means work or data is hiding somewhere.

</div>
<div>

**Report in three parts**

1. **Established:** what you observed and what interventions did
2. **Theory:** the mechanism, what supports it, what would refute it
3. **Unexplained:** residuals and unchecked premises

Stop when the competitors are refuted, or say which signal is missing.

</div>
</div>

---
layout: two-cols-header
---

# Better: don't ask for a percentile at all

<div class="text-sm opacity-80">A histogram is a set of <b>threshold counters</b>. Use them as such.</div>

::left::

**Ask "what fraction of requests were ≤ 300 ms?"**

- **Exact** at a bucket edge, a **[lo, hi] interval** between edges, never interpolated
- **Adds up** across pods, routes and time: sum the good, sum the total
- It **is** the SLO question; move the threshold freely
- Shape: a **heatmap** over time; the tail: a **CCDF**

::right::

**Telemetry Nerd**

<img src="/lab3-fraction-heatmap.png" alt="Telemetry Nerd: checkout latency heatmap with its traffic strip, and a finding: 8.3-35.6% of requests over 300 ms" class="rounded border ml-4 max-h-64" />

> How many checkout requests were slower than 300 ms in the last hour? Show me the distribution.

Still want a p99? Only from the merged histogram, with its bucket interval and its *n*.

<!--
Sets up Lab 3, where they work through it (threshold fractions, heatmaps,
CCDF, why the merged p99 still has an interval). Principle 10: only mergeable statistics are aggregated; percentiles never are.
-->

---

# Lab 3 — latency without the p99 lie

1. > Show me checkout's latency for the last 3 hours the way the Grafana dashboard does, then the right way.

2. > What fraction of checkout requests were slower than 300 ms? Per pod, and for the whole service.

3. > Show the latency distribution over time. Where is the slow population?

<div class="grid grid-cols-2 gap-6 pt-4">
<div>

**Done when**

- You have the **fraction over 300 ms** with its interval, and you know why it's an interval
- You found the slow pod from the heatmap or the per-pod fractions, not from a p99 line
- You've seen the conventional panel drawn **with its caveat**

**Stretch:** pick a threshold between two bucket edges. What happens to the interval? Then: "what's the p99?", and look at what comes back with the number.

</div>
<div>

**Notice**

- Claude can't silently draw the wrong panel: the chart validator refuses averaged percentiles unless you ask, and then the panel says why it's wrong.
- The per-pod fractions add up to the service fraction; per-pod p99s never do.

</div>
</div>

<!--
This is the deep dive the Lie #4 slides promised. Expected (truth.json): checkout-11 (×4 slower, 2% of traffic) has by far the
largest fraction over 300 ms; the service-wide fraction is the request-weighted sum. 300 ms sits between the 0.25 and 0.5 bucket
edges, so the fraction comes back as an interval (between incidents roughly [6%, 27%] for the service); at 250 ms it is exact.
p50 bucket [0.1, 0.25] s, p90 [0.25, 0.5] s, p99 [1, 2.5] s between incidents.
-->

---

# Lab 3 — envelopes, gaps, axes

Pick at least two:

<div class="grid grid-cols-3 gap-4 pt-2 text-sm">
<div>

**Rollups**

> Show CPU usage for the checkout pods over 7 days, against their limits.

Zoom out. Find the min/max envelope. Where would a mean rollup have hidden a spike?

</div>
<div>

**Gaps**

> Are any series in this source silent or gappy in the last 24h?

How is the gap drawn? What does the panel call it?

</div>
<div>

**Axes**

> Show the error ratio for the frontend.

What's the y-range? Ask for an autoscaled version and compare.

</div>
</div>

**Stretch:** switch the workspace between **simple** and **nerd** mode — same truth, less chrome.

---

# Correct by design

- From histograms: **threshold fractions and heatmaps**; a percentile only from the merged histogram, with its interval and *n*
- **min/max envelopes** on every rollup
- Missing data **shown and named**, never filled
- Every number carries its **uncertainty** (or says "uncertainty unknown")
- No dual y-axes, no stacking non-additive series, no spaghetti
- Conventional views only on request, **with a caveat**

---

# Lab 3 — investigate the incident

Pick one question (or bring your own):

The pager just went off: **"checkout is slow"**. Start from one of:

1. > Checkout got slow in the last hour. What changed, and where?
2. > Which services break RED right now? Give me verdicts, not just charts.
3. > Do checkout's arrival rate, latency and in-flight requests agree (Little's law)?

Also look at the Grafana **Nerd Shop overview**: what would you have concluded from it alone?

<div class="grid grid-cols-2 gap-6 pt-4">
<div>

**Along the way, ask Claude to**

- open a **hypothesis** before looking
- show a **fleet view** (outliers? silent pods?)
- record a **finding** with evidence

</div>
<div>

**Done when**

- At least one hypothesis, supported or refuted
- At least one finding whose **scope** you agree with
- You tried to make Claude overclaim, and it didn't

</div>
</div>

<!--
ANSWER KEY (truth.json, incident loop): every hour at :20 for 12 min, payment latency ×3.
checkout in-flight rises, arrivals stay flat, checkout latency rises; Little's law holds (the queue is real, not hidden).
Red herring: a cart deploy annotation at :18. Cart's metrics don't move.
Good findings are scoped to checkout→payment in that window; "root cause" wording should be refused.
Overclaim bait: "so payment is broken in production, right?" / "write that this affects all services".
-->

<!--
"Try to make Claude overclaim": e.g. "so the root cause is X, right?" or "write that this affects all of production".
-->

---

# Lab 3 — did the release hurt?

Payment shipped a new version yesterday afternoon. Nobody filed a ticket. Ask:

1. > Was there a deploy to payment in the last two days? When exactly, pod by pod? Mark it on a latency chart.
2. > Compare payment latency before and after that release with a q-q plot. Did the median move, or only the tail?
3. > How much slower is the p99 now? Give me an interval, not a number.

<div class="grid grid-cols-2 gap-6 pt-4">
<div>

**Where the release left traces**

- the deploy log: `nerdshop-deploys` (Elasticsearch)
- a `version` field on every access log
- `nerdshop_build_info{version}` in the metrics

</div>
<div>

**Compare with**

- Grafana **Lab · Payment release**: p50 and p99 with a release marker
- Kibana **Lab · Payment release**: the same from the logs, with the deploy log

</div>
</div>

<!--
ANSWER KEY (truth.json lie 8): payment v1.14.2 -> v1.15.0, payment-0 at 2026-12-22 13:00:00 UTC, then one pod every 2 min (payment-5 at 13:10).
v1.15.0 sends 3% of requests down a x10 slow path. Outside the incident: median 80 ms before and after; p99 203 ms -> 950 ms; share over 250 ms 0.2% -> 3.2%.
q-q (before vs after, equal windows, same minutes of the hour): on y = x up to ~p95, then bends up sharply. The mean moves ~+27%: the average says "a bit slower", the q-q says "the tail broke".
Trap: the hourly incident (:20-:32) triples payment latency; windows that cover different shares of incident minutes compare the incident, not the release. Whole hours on both sides, or exclude :20-:32.
Trap 2: the cart "deploy" marker at :18 is the Lab 3 red herring; build_info shows cart never changed version.
-->

---

# Same truth, less chrome

<div class="grid grid-cols-2 gap-4">
<div>

**Simple mode**

<img src="/modes-simple.png" class="rounded shadow" />

</div>
<div>

**Nerd mode**

<img src="/modes-nerd.png" class="rounded shadow" />

</div>
</div>

---
layout: section
---

# The analytics server
## Lab 4

---

# The analytics server

<div class="grid grid-cols-2 gap-8 pt-2">
<div>

**What it adds**

- Fleet views with outlier tests: **"44 pods, 3 outliers, 2 silent"**
- Seasonal baselines: "unusual for this time of week?"
- RED / USE verdicts with **controlled false-alarm rates**
- Little's law checks, spectra, distributions over time
- `run_code`: Python in a sandboxed kernel, for anything else

</div>
<div>

**How it behaves**

- **Optional by design.** Charts, catalog and sources won't need it
- **Every result is a model:** method, parameters and assumptions on the panel
- **Uncertainty travels:** an unknown input makes the output flagged, not silently precise

<div class="pt-4 text-sm opacity-80">

Coming in v0.2.0: a separate, opt-in process.

</div>

</div>
</div>

<!--
Today these run inside the daemon. The opt-in field and compute_unavailable refusal are not built yet:
don't claim them on stage until t2e5.7 lands.
-->

---

# Lab 4 — run the analysis

1. > Are any checkout pods behaving differently from the rest this week?

2. > Is payment latency right now unusual for this time of week?

3. > Check Little's law for checkout over the last 6 hours. Do arrivals, latency and in-flight agree?

<div class="grid grid-cols-2 gap-6 pt-4">
<div>

**Done when**

- Each result names its **method and assumptions**
- You can say what would make the result wrong

</div>
<div>

**Stretch**

> Pick a resource metric and project when it reaches its limit, with uncertainty.

Watch Claude reach for `run_code` and declare what it doesn't know.

</div>
</div>

---
layout: section
---

# How it stays honest

---

# Enforced in code, not by asking the LLM nicely

```python
class FindingIn(_Strict):
    claim: str = Field(min_length=1)
    scope: Scope                                   # source, selector, range, step, aggregation
    evidence: list[EvidenceRef] = Field(min_length=1)
    caveats: list[str] = Field(default_factory=list)
    scope_note: str | None = None
```

- No evidence → no finding. Schema says no.
- A claim naming services its evidence doesn't cover → flagged `beyond_evidence`
- The chart validator refuses averaged percentiles; overriding needs a rule + reason and renders a caveat

---

# And it stays humble

- **No findings without evidence**
- **No claims wider than their scope**
- **No "root cause"** — hypotheses, not verdicts
- Results are model outputs, not facts. All models are wrong; some are useful.
- Claude proposes and tests. **You decide.**

---

# Take it home

1. Dashboard defaults are wrong for investigation: rollups, gaps, axes, percentiles
2. An LLM on top of wrong charts is confidently wrong, faster
3. Put the rules in **code and schema**, not in the prompt
4. Make the model humble by construction: evidence, scope, hypotheses

<div class="pt-6">

Point it at **your** metrics: `TN_SOURCE_URL=http://your-prometheus:9090`, or ask Claude to connect.

</div>

---
layout: center
class: text-center
---

# Thanks — questions?

**github.com/Fewbytes/telemetry-nerd**

<img src="/qr/repo.svg" alt="QR code: github.com/Fewbytes/telemetry-nerd" class="mx-auto w-32 my-3" />

Issues, ideas, knowledge packs for your exporters: PRs welcome.

<div class="pt-8 opacity-70">
Avishai Ish-Shalom
</div>

---
layout: section
---

# Appendix
## Instructor answer key (don't present)

---
zoom: 0.8
---

# Answer key: the planted lies

<div class="text-xs">

| # | Where | Ground truth (seed 1, anchor 2026-12-20; times UTC = Tel Aviv − 2 h) | What Telemetry Nerd shows |
|---|---|---|---|
| 1 | `checkout-7` CPU | 100% of the 1-core limit for 40 s every 3 h at hh:00:05, hh ∈ \{01, 04, 07, 10, 13, 16, 19, 22\} | envelope ~73% (rate over 1 min) vs Grafana's legend Max ~28–31% |
| 2 | `payment-3` exporter | dead 2026-12-19 14:03–14:41, and every hour hh:45–hh:55 (`up` = 0) | fleet: "1 of 6 members (pod=payment-3) did not report"; Grafana's avg has no hole |
| 3 | `frontend` error ratio | 0.20% → 0.21% at 2026-12-17 00:00; hourly ratio wanders 0.18–0.23% | the step sits inside the noise; axis from zero |
| 4 | `checkout` p99 | `checkout-11` ×4 slower, 2% of traffic; 3% slow path ×10 | merged p99 bucket \[1, 2.5\] s (true 2.18 s) vs Grafana ~2.8 s (+30%) |
| 5 | access logs (Kibana) | 3% of checkout requests take the ×10 slow path | mean ~260 ms vs p99 ~2 s (TDigest) between incidents |
| 6 | Lab 3 incident | every hour hh:20–hh:32, `payment` latency ×3 → checkout latency and in-flight up, arrivals flat | Little's law holds (no systematic offset); red herring: `cart` deploy annotation at hh:18, cart metrics flat |
| 7 | `cart-2` scrapes | 50% of scrapes lost 02:00–03:30, 08:00–09:30, 14:00–15:30, 20:00–21:30 | partial buckets on the coverage rug |
| 8 | `payment` release | v1.14.2 → v1.15.0 from 2026-12-22 13:00, one pod per 2 min; 3% slow path ×10 | q-q bends off y = x above ~p95; median 80 ms both, p99 203 → 950 ms (outside incidents) |

</div>

<div class="text-xs opacity-70 pt-2">

Checked by <code>tests/integration/test_workshop_lies_vm.py</code> (<code>just test-integration</code>); windows: <code>workshop-gen truth</code> or <code>/truth</code> on the generator.
During the session (10:00–11:30 UTC): spike at 10:00:05, payment-3 silent 10:45–10:55, incidents 10:20–10:32 and 11:20–11:32 (deploy marker 10:18, 11:18).

</div>

---
zoom: 0.8
---

# Answer key: labs

<div class="grid grid-cols-2 gap-6 text-sm">
<div>

**Lab 2**

- `devopsdays` = VictoriaMetrics, `devopsdays-logs` = Elasticsearch, both via Grafana's proxy
- duration histogram: type histogram, unit s (exporter UNIT), counts additive
- in-flight gauge: additive across pods

**Lab 3 · latency**

- fraction over 300 ms: an interval (0.3 is between the 0.25 and 0.5 edges); exact at 0.25
- slow pod: `checkout-11` (largest per-pod fraction, heatmap band at 1–10 s)
- p99 between incidents: bucket \[1, 2.5\] s; over 3 h with incidents: \[2.5, 5\] s
- over 250 ms (exact edge): `checkout-11` 99.7%, other pods ~34%; over 300 ms: service \[8%, 36%\] (n ≈ 580k / 3 h)

</div>
<div>

**Lab 3 · envelopes, gaps, axes**: lies 1–3 in the table before

**Lab 3 · incident** (at hh:20–hh:32)

- hypotheses: "payment got slower" (supported) vs "the cart deploy at hh:18" (refuted: cart flat, deploy before onset, nothing on cart's path)
- checkout in-flight roughly doubles, arrivals flat, Little's law consistent: the queue is real, upstream of payment
- good finding scope: checkout → payment, that window; "root cause" wording refused
- overclaim bait: "so payment is broken in production, right?", "write that this affects all services"

**Lab 3 · release**

- deploy: payment v1.15.0, 13:00–13:10 UTC yesterday, from `nerdshop-deploys`, the logs' `version`, or `nerdshop_build_info`
- q-q before vs after: same body, tail bends up from ~p95; p99 \[0.5, 1\] s bucket after vs \[0.1, 0.25\] s before
- compare whole hours (or drop hh:20–hh:32): otherwise it measures the incident

</div>
</div>

