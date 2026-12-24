"""MCP tools. Results are compact JSON: handles, summaries, caveats, links. Never raw series."""

from __future__ import annotations

import json
import logging
import re
from collections.abc import Callable
from contextlib import AbstractContextManager, nullcontext
from typing import Any, Literal

from mcp.server.mcpserver import MCPServer
from mcp.server.mcpserver.exceptions import ToolError, UnexpectedToolError
from pydantic import ConfigDict, TypeAdapter, ValidationError, model_validator

from telemetry_nerd.charts.spec import Window
from telemetry_nerd.charts.yview import YView
from telemetry_nerd.core.cause_hint import cause_hint
from telemetry_nerd.core.code_ops import CodeDisabled
from telemetry_nerd.core.evidence_discipline import citable_statistics
from telemetry_nerd.core.littles_compact import compact as littles_compact
from telemetry_nerd.core.littles_compact import statistics as littles_statistics
from telemetry_nerd.core.panel_compute import ComputeUnavailable
from telemetry_nerd.core.plot_table import BAR_KINDS, SAMPLE_PLOT_KINDS, check_compute_opt_in
from telemetry_nerd.core.service import (
    NOTHING_ASSERTED,
    AssertedFacts,
    ChartRejected,
    TelemetryService,
)
from telemetry_nerd.core.tables import plot_columns as plot_table_columns
from telemetry_nerd.core.wire import with_cite
from telemetry_nerd.mcp.shapes import EvidenceContext, ShapeError, finding_in, hypothesis_scope
from telemetry_nerd.model.discovery import MetricType
from telemetry_nerd.model.errors import NotFound
from telemetry_nerd.model.jsonsafe import dumps
from telemetry_nerd.model.time import format_duration, iso, parse_duration, parse_time
from telemetry_nerd.retro.models import LessonScope
from telemetry_nerd.sources.base import SourceError
from telemetry_nerd.sources.grafana import (
    ES_TYPES,
    discover_datasources,
    probe_backend,
    proxy_url,
)
from telemetry_nerd.sources.kibana import discover_index_patterns
from telemetry_nerd.sources.oauth import TokenProvider
from telemetry_nerd.sources.public import PUBLIC_SOURCES
from telemetry_nerd.sources.spec import AuthRef, OAuthRef, SourceSpec
from telemetry_nerd.workspace.graph import GraphError, GraphView
from telemetry_nerd.workspace.models import (
    AnnotationIn,
    Finding,
    GapIn,
    HypothesisScope,
    HypothesisStatus,
    Stance,
)

INSTRUCTIONS = """\
Telemetry Nerd: an evidence-first telemetry workspace shared with the user's browser.
- Load the `triage` skill for an incident (slow, errors, what changed): the flow and when to stop.
- Load the `evidence` skill before finding_create or hypotheses: scope, uncertainty, sources.
- Load the `charting` skill to pick the view (mark, y-view, overlay) that answers a question.
- `query` fetches a PromQL/MetricsQL expression as min/max/avg/count buckets and returns a
  dataset handle plus a compact summary. Write native PromQL/MetricsQL.
- Sources: `source_list` shows what is connected. To look at other data, `source_connect`
  it (Prometheus, VictoriaMetrics, Thanos, Mimir, or a Grafana datasource proxy URL);
  no restart is needed. Never ask for or pass a raw token: use auth_file/auth_env.
  `query(source=...)` picks the source.
- `show` draws a dataset as a panel. Every panel must answer an explicit question; phrase
  it as the question the graph answers. Share the returned URL with the user.
  A plain counter selector is drawn as its rate (the answer's `auto` says so); `raw=true` draws
  the running total. A metric the catalog bounds on both sides gets its natural axis.
- When one outlier or a faded low-n bucket squashes a panel's y range, `suggest_y_view` (e.g.
  mode=meaningful) with a one-line reason; do not re-query to hide data.
- To ask "is now different from before?" about a time panel, `show_marginal(panel,
  reference=previous|week)`; against the metric's learned normal, `reference=profile` (hourly
  means vs the operating profile's same seasonal hours; plain series only); cite n for both time ranges and whether it is requests or per-step samples.
- Periodicity (cron, GC, retries, scrape artefacts, diurnal): `spectrum(dataset)`. Report only
  `significant` peaks with their interval, cite `evidence`; say which periods cannot be seen
  (shorter than `limits.shortest` = 2 x query step, longer than range/2). red_noise: long periods look
  more significant than they are.
- "Is this metric stable / drifting / shifted / periodic / in control?": `analyze(dataset)`, then
  `show(dataset, question, mark="spc")`. State the verdict with its reasons and numbers, the
  baseline time range the control limits came from, n_eff, and caveats; cite `evidence`. "Has it
  changed since yesterday / last week?" as SPC: `analyze(dataset, baseline="day"|"week"|"previous")`.
- "Is now unusual for this time of day / week?": `compare_seasonal(dataset)` (also when
  analyze/spectrum/show `suggest` it), then `show(dataset, question, mark="seasonal")`. State the
  reference it chose (cycles, alignment/timezone, excluded cycles), the ratio with the normal
  range, and say so when history is insufficient. Latency (percentile series, distributions):
  compared as one histogram per cycle, no seasonal panel; draw what its `draw` says
  (`mark="histogram"` per cycle).
- Many series of one metric ("CPU of all nodes", > 5 pods): `fleet(dataset)`, then
  `show(dataset, question, mark="fleet")`; never 100 lines. State the member count, spread,
  the named outliers (kind, since, effect with interval), churn and missing share. Never for
  percentile series (compare per-member rates or threshold fractions).
- Filters: `filter(dataset, kind, period, reason)` only when the question needs it: lowpass for
  trend/sustained shift, highpass to remove baseline/diurnal before looking for spikes/steps,
  bandpass around a spectrum peak. Never filter percentiles or raw counters. `show` the result;
  state the filter and why in your answer; raw stays one click away for the user.
- Latency of a service that returns errors: `split_outcome(dataset)` opens successful and failed
  requests as two panels (fast errors flatter latency, slow ones hide in it). Say which label and
  values it used and what it left out (4xx, unknown values).
- Report caveats from summaries (gaps, settling, fake_resolution) when you describe data.
- NEVER present a percentile without its sample count. A quantile over n samples is
  meaningless unless n >= ~10/(1-q) per bucket: p50 ~20, p95 ~200, p99 ~1000, p99.9 ~10000.
  Always query the count behind it (histogram_count(increase(...[w])) or
  increase(..._count[w]), w the query window) and say where the percentile is not meaningful.
- NEVER AGGREGATE PERCENTILES — not across series (sum/avg/max of histogram_quantile or of
  summary {quantile=...} series) and not across time (avg_over_time, rollups, downsampling
  of a percentile series). Aggregate the underlying histogram first, then take the quantile
  once: histogram_quantile(q, sum by (...) (rate(x[w]))). Likewise divide sums by counts
  only after aggregating both: histogram_sum(sum(rate(x[w]))) / histogram_count(sum(...)).
- Histograms first: for latency, `query_distribution` the histogram (the `_bucket` metric or
  native histogram, no functions) and `show` it (heatmap). Use `show(mark="histogram",
  windows=[spike, baseline])` to compare time ranges and cite n per time range. Quantiles only on
  request; distribution summaries give them as the BUCKET holding them, never a value.
  For "p95 over time" when a histogram exists, prefer `query_distribution` +
  `show(mark="percentiles", quantiles=[0.5, 0.95])` over `histogram_quantile`: each step shows
  the bucket holding q, only where n is enough. For tails use `show(mark="ccdf", windows=[...])`.
- "What fraction was slower than X?" is `fraction_over` on a distribution dataset: exact at
  bucket edges, bounded inside a bucket; cite its `evidence` statistic.
- Write rate(x[$__rate_interval]) (quantiles too), not a fixed [1m]/[5m], before analyze, verdicts
  or charts: it is the shortest query window the series interval allows at this query step. A query window
  spanning many steps makes neighbouring points share data, so a 10-minute time range at a 5s
  step under [1m] holds ~10 independent values (effective n), and analyze reports
  insufficient_data (its `hint` says so) or misses a short surge.
- Never look at latency alone: show it with throughput, and with concurrency when relevant
  (Little's law: mean concurrency L = throughput λ x mean latency W; W from
  histogram_sum/histogram_count, not from a percentile). "Do concurrency, throughput and latency
  agree?" is `check_littles_law(binding=... | arrival_rate, latency, concurrency)`, then
  `show(<its concurrency dataset>, question, mark="littles")`. Special-cause windows first when
  the summary opens with them: the verdict answers only whether L = λW holds overall, so
  `consistent` with promoted load-peak windows is an incident at those windows, not "nothing
  happened". Then the discrepancy (L − λW and L/(λW) − 1 with the measurement interval, whatever
  the verdict), then the verdict
  with each variation's source — measurement system (interval; systematic offset), common cause
  (small-system ±X% per window), special cause (transient windows; say "at a load peak"
  explicitly) — then warnings, every assumption marked flagged/assumed, the hints; cite
  `evidence`. No concurrency signal: say the check cannot be done; never derive L.
- Scope every claim: source, selector, time range, step. Do not generalize beyond it.
- Results are model outputs, not facts: say "under model M (its assumptions) ..." or "consistent
  with ...", citing the model the op states. When an op reports an optimistic and a cautious
  model (analyze `stability.departure`: Poisson vs clustered events), the label rests on the
  cautious one; give the optimistic p only as context, and say where its dispersion came from
  (`dispersion_source`: the series' own earlier `history`, the range's `baseline_spread`, the
  operating `profile`, or the `judged` steps themselves; `departure.history.used` false: the
  history's rate was not the range baseline's, `not_used` says how). A model that does not
  apply reports `insufficient_data` (principle 19): `departure.status` insufficient_data names
  the failed condition (`departure.insufficient`: required vs observed; all checked in
  `conditions`); say the departure was not decided and why, never call it a change or
  stable; `longer_baseline` gives the earlier start to analyze over to decide it. A counter
  born in the range reads as 0 events in its history where its live sibling reports
  (`history_absent_as_zero`, `departure.history.absent_as_zero`): that rules out one error
  process all along, not one born at the range's start, so on a short range baseline it stays
  insufficient until analyzed over the earlier start. Its own, weaker claim is
  `stability.new_events` (verdict `new_events`, 1qnq): no events in the history window while
  the sibling reported, so the events are new, beginning at or before `first_event`; it does
  not date the onset within the range ("new since <history start>, first seen at <first_event>",
  never "started at"), and it holds only with its `conditions` met (absent from every history
  step with the sibling reporting, the sibling through the history window, enough history
  steps). A series merely missing from its history with no sibling is unknown, never new.
  `stable` needs a model that judged the judged points (the series' `conditions`:
  `judged_by_a_model`, `baseline_calm`, 09qv.3; `conditions_met` when all held); no
  applicable model (e.g. a few points after a constant baseline, or a reference baseline
  holding an earlier episode) reads `insufficient_data`, never stable: say which models
  declined and why.
- `workspace_get` shows open threads (user questions awaiting you), hypotheses, findings.
  `reply` answers a thread. `hypothesis_create`/`hypothesis_update` track explanations.
- `hypothesis_create` names the suspected service/resource (a label value or metric you query);
  `scope` ({selector, start, end, source?}) says where it applies.
  `hypothesis_update(status="supported")` is refused unless the statement names a concrete
  subject, a finding with stance=for backs it, and an alternative was considered (another
  hypothesis refuted/inconclusive, or `alternatives_considered`: which ones, how ruled out).
  `refuted` needs a finding against it (or `reason`: what rules it out, citing findings).
  `hypothesis_update(hidden=true, hidden_reason=...)` puts a duplicate/off-topic/superseded/
  decoy hypothesis aside without a verdict; reversible (`hidden=false`), never deletes it.
- A finding links several hypotheses, one stance each: `finding_create(hypotheses=[{"id":
  "h1", "stance": "for"}, {"id": "h2", "stance": "against"}], ...)`. A thread reply cannot be
  evidence: when data or a user reply contradicts a hypothesis, record the data as a finding
  linked to it with stance="against", then `hypothesis_update`: that is how the contradiction
  surfaces on it.
- `finding_create` needs a scope and evidence; a statistic states its uncertainty: an
  interval, exact, or `uncertainty_unknown: true` when none can be derived. Unknown is citable
  but never silent: the finding carries `uncertainty unknown` (say so when you report it).
  Derive an interval first where you can (bootstrap, effective n, bucket bounds, Wilson).
  A tier-1 op over data of unknown uncertainty (a code output) still gives evidence with its
  own interval, marked `params.input_uncertainty` + caveat `input_uncertainty_unknown`: that
  interval is a lower bound; pass the statistic as is and say so.
- A claim names only entities (service, pod, job values) its cited evidence covers; otherwise
  finding_create refuses it (claim_beyond_evidence) and lists the datasets that hold them: cite
  those. Only when the claim must reach further, pass `scope_note` with why (flagged
  beyond_evidence). Report the result's `scope` status (covered | beyond_evidence |
  undetermined) and `source_flags` (variation source derived from the op, or undetermined).
- Summaries carry `coverage` per series (share of expected samples, longest gap; `pct` is null when nothing could be judged: all unknown or source-filled) and `unknown_spans` ([start, end, reason]); `silent_members` (alive but no samples; top few named, `silent_more` counts the rest; may be the sick ones); missing data is evidence too — scope claims around it.
- `gap_create` records a signal you wish existed. `annotate` marks events/regions/thresholds.
- When you tell the user to look at an object ("see p5"), also call `highlight(object, note?)`
  so it is accented in their UI; `unhighlight` clears it. Mention ids like p5/f2 in text: they
  become hoverable chips.
- Before charting unfamiliar metrics, check what the catalog knows: `catalog_search` (words
  match names and descriptions)/`catalog_get` (run `source_learn` once per source).
  "Which services exist, and what does each report?" is `entities(kind="service")` (label index,
  cheap): start the blast radius there, with `binding_suggest(kind="RED")` over every service
  (span metrics `traces_span_metrics_*` cover services with no HTTP/RPC metrics of their own).
- An empty result (`empty_result`, a catalog `note`) is absence of evidence, not evidence of
  absence. Never say a service or signal does not exist unless `entities` (or a series check)
  was run and is cited; otherwise say it was not found where you looked. When you work out what a metric is (unit, type, role,
  bounds), record it with `catalog_write` and a basis; never claim a unit you cannot justify.
  Relations (`catalog_relate`: bounded_by, part_of, ...) and model bindings (`catalog_bind`:
  littles_law, RED, USE) go the same way; a binding role with no signal raises a Gap.
  `binding_suggest` proposes bindings (RED per service, USE per instance/device, Little's law
  triples) from names, packs and relations: check the picks and alternatives, then
  `binding_accept` or `catalog_bind`. `show_binding` draws a binding (or a suggestion) as one
  linked panel group: shared time axis, per-role form, gap cards for missing roles.
  "Is it healthy / what moved first?" is `binding_verdict(group=<pg id> | kind+key |
  suggestion)`: per role changed / no_change against stated reference time ranges, its pattern and
  onset interval, and which signal moved first (only when onset intervals do not overlap);
  one family-wise alpha over the roles. Report the reference and the alpha; cite `evidence`.
  Load the `model-views` skill before binding or judging: the workflow, how to report verdicts
  honestly, how to read the Little's law check and its assumptions, worked examples.
- When you can read the service's repo, `catalog_context` turns its metric registrations,
  dashboards and docs into cited claims (description, type, unit): find the files with rg, read the
  few that matter, send their text. Say where a claim came from when you cite it.
- `catalog_scan` measures a bounded set of metrics over a short time range (resets, small decreases,
  negatives) and files contradictions with declared types or bounds as system findings; a short
  time range only suggests, so say so when you cite it.
- `workspace_activity` lists what the user did since a sequence number.
- Lessons from earlier sessions: `lessons_for(source, services)` once the scope is known; a
  lesson is a prior to check, not evidence. At the end (/telemetry-nerd:wrap), propose what the
  investigation established: `catalog_propose` (catalog values, with evidence) and
  `lesson_propose` (scope never broader than its evidence); the user decides in the UI.
- A new, unrelated question is a new workspace: `workspace_create(title, question)`;
  `workspace_list` / `workspace_switch` go back to an earlier one. Ids are global, so `p3`
  always means the same panel. A tool call never changes the workspace except these.
- Tier-2 `run_code` is for the long tail only: tier-1 tools first. Declare `inputs` (dataset
  handles) up front, print only small aggregates, declare uncertainty or `exact` on every output
  (a no_uncertainty output is citable only flagged 'uncertainty unknown'), `show` results. Read a failed run in full with
  `code_get`. Load the `tier2-code` skill before writing code: when to use it, the `tn` API, how
  to declare intervals, worked examples.
"""


WORKSPACE_LIST_BYTES = 1900


def _workspace_row(w: dict) -> dict:
    """A workspace_list row: title and question cut to the list caps, non-zero counts only.

    Only the list is capped; workspace_create/update/promote return the full text."""
    row: dict = {"id": w["id"], "title": w["title"][:60]}
    if w.get("question"):
        row["question"] = w["question"][:80]
    if w.get("archived"):
        row["archived"] = True
    row["last_activity"] = w["last_activity_ms"]
    row.update({k: n for k, n in w.get("counts", {}).items() if n})
    return row


def _trim_to_fit(items: list, render: Callable[[list], dict]) -> tuple[list, int]:
    """Drop items from the end until `render(items)` dumps within WORKSPACE_LIST_BYTES
    (principle 6: the result stays small). Returns the kept items and how many were cut."""
    items = list(items)
    cut = 0
    while items and len(_dump(render(items))) > WORKSPACE_LIST_BYTES:
        items.pop()
        cut += 1
    return items, cut


def _auth_ref(
    auth_env: str | None, auth_file: str | None, auth_scheme: str, auth_region: str | None = None
) -> dict | None:
    """The auth reference (never the secret) a tool's auth_env/auth_file/auth_scheme name.
    sigv4 takes neither auth_env nor auth_file (credentials come from the AWS chain) but needs
    auth_region, so it is recognized on scheme alone."""
    if auth_scheme == "sigv4":
        return {"scheme": "sigv4", "region": auth_region}
    if auth_env is None and auth_file is None:
        return None
    return {"env": auth_env, "file": auth_file, "scheme": auth_scheme}


def _dump(obj: dict) -> str:
    return dumps(obj, separators=(",", ":"))


def _issues(e: ValidationError) -> str:
    return "; ".join(
        f"{'.'.join(str(x) for x in err['loc']) or '<root>'}: {err['msg']}" for err in e.errors()
    )


def _source_error(e: SourceError) -> ToolError:
    return ToolError(f"{e} (hint: {e.hint})" if e.hint else str(e))


GAP_EXAMPLE = (
    '{"missing_signal": "queue depth of the payments worker", '
    '"needed_for": "saturation of the payments service", '
    '"suggestion": {"name": "payments_queue_depth", "type": "gauge", "labels": ["worker"]}}'
)
_METRIC_TYPES = ("counter", "gauge", "histogram", "summary")


def _guess_type(name: str) -> str:
    return (
        "counter"
        if name.endswith("_total")
        else "histogram"
        if name.endswith("_bucket")
        else "gauge"
    )


def _gap_suggestion(raw: Any) -> Any:
    """Accept the shapes Claude naturally tries: a dict with `metric` for `name`, labels as a
    string, or a bare string 'name', 'name (gauge)', 'name:gauge'. Anything else is left for the
    model validation to reject with the expected example."""
    if isinstance(raw, str):
        parts = [p for p in re.split(r"[\s:()\[\],]+", raw.strip()) if p]
        if not parts:
            return raw
        kind = next((p.lower() for p in parts[1:] if p.lower() in _METRIC_TYPES), None)
        return {"name": parts[0], "type": kind or _guess_type(parts[0])}
    if isinstance(raw, dict):
        d = dict(raw)
        if "name" not in d:
            for alias in ("metric", "signal", "metric_name"):
                if alias in d:
                    d["name"] = d.pop(alias)
                    break
        if isinstance(d.get("labels"), str):
            d["labels"] = [x for x in re.split(r"[\s,]+", d["labels"]) if x]
        if isinstance(d.get("type"), str):
            d["type"] = d["type"].strip().lower()
        if "type" not in d and isinstance(d.get("name"), str):
            d["type"] = _guess_type(d["name"])
        return d
    return raw


def _gap_args(missing_signal: Any, needed_for: Any, suggestion: Any, description: Any) -> dict:
    sug = _gap_suggestion(suggestion)
    sug_name = sug.get("name") if isinstance(sug, dict) else None
    return {
        "missing_signal": missing_signal or description or sug_name,
        "needed_for": needed_for or description,
        "suggestion": sug,
    }


def _group_basis(g) -> str:
    if g.basis == "suggestion":
        return g.suggestion
    if g.basis == "supplied":
        return "supplied by caller"
    return f"binding ({g.binding_origin})"


def group_summary(g, ui_url: str) -> dict:
    """What Claude needs back from show_binding: panel ids per role, how each is drawn, gaps."""
    roles: dict[str, dict] = {}
    for r in g.roles:
        if r.view == "gap":
            roles[r.role] = {
                "gap": r.gap,
                "suggest": r.suggestion.model_dump() if r.suggestion else None,
                "why": r.why,
            }
            continue
        d: dict = {"metric": r.metric, "form": r.form, "view": r.view}
        if r.panel:
            d["panel"] = r.panel
        if r.members is not None:
            d["members"] = r.members
        if r.error:
            d["error"] = r.error
        if r.notes:
            d["notes"] = r.notes
        roles[r.role] = d
    out = {
        "group": g.id,
        "url": f"{ui_url}/#/group/{g.id}",
        "kind": g.kind,
        "key": g.key,
        "basis": _group_basis(g),
        "range": {"start": iso(g.start_ms), "end": iso(g.end_ms)},
        "step": format_duration(g.step_ms),
        "roles": roles,
        "gaps": [r.role for r in g.roles if r.view == "gap"],
    }
    if g.notes:
        out["notes"] = g.notes
    return out


def _fail(e: Exception) -> ToolError:
    """Message plus a hint so Claude can fix the call."""
    if isinstance(e, ValidationError):
        return ToolError(f"invalid arguments: {_issues(e)} (hint: fix the listed fields)")
    if isinstance(e, NotFound):
        return ToolError(f"{e} (hint: check the id against workspace_get)")
    return ToolError(f"{e} (hint: check the arguments)")


log = logging.getLogger(__name__)


def crash_message(name: str, e: BaseException) -> str:
    """What Claude reads when a tool crashed (an exception no tool anticipated): the tool, the
    exception type and its message. The SDK withholds a crash's text (UnexpectedToolError carries
    only 'Error executing tool <name>'), which left Claude a bare error with nothing to act on
    (gzrz); this is a local daemon, its own exception text is safe to show."""
    root = e.__cause__ if isinstance(e, UnexpectedToolError) and e.__cause__ else e
    while isinstance(root, UnexpectedToolError) and root.__cause__ is not None:
        root = root.__cause__
    return (
        f"internal error in {name}: {type(root).__name__}: {root or '(no message)'} "
        "(a telemetry-nerd bug, not your arguments: retrying the same call will fail the same "
        "way; reach the data another way, e.g. query, and mention the error to the user)"
    )


class TelemetryMCP(MCPServer):
    """MCPServer whose crashes reach Claude as a message naming the tool and the exception.

    Every call runs pinned to one workspace (spec D4): `pin` is entered at call entry, and the
    pin is a ContextVar, so sync tools (anyio worker threads) and tasks the tool spawns keep it.
    """

    pin: Callable[[], AbstractContextManager[Any]] = nullcontext

    async def call_tool(self, name: str, arguments: dict[str, Any], context: Any = None) -> Any:
        try:
            with self.pin():
                return await super().call_tool(name, arguments, context)
        except UnexpectedToolError as e:  # a ToolError subclass: first
            if (cu := _compute_cause(e)) is not None:  # spec 5.1: the structured refusal
                raise ToolError(_dump(cu.payload())) from cu
            log.error("tool %s crashed", name, exc_info=e.__cause__ or e)
            raise ToolError(crash_message(name, e)) from e.__cause__
        except ToolError as e:
            if (cu := _compute_cause(e)) is not None:
                raise ToolError(_dump(cu.payload())) from cu
            raise


def _compute_cause(e: BaseException) -> ComputeUnavailable | None:
    """The compute_unavailable a tool error came from, if any (spec 5.1)."""
    seen: set[int] = set()
    cur: BaseException | None = e
    while cur is not None and id(cur) not in seen:
        if isinstance(cur, ComputeUnavailable):
            return cur
        seen.add(id(cur))
        cur = cur.__cause__ or cur.__context__
    return None


def _finding_result(f: Finding, ui_url: str) -> dict:
    """finding_create's answer: what the server derived for the recorded finding."""
    out: dict = {"finding": f.id, "url": f"{ui_url}/#/finding/{f.id}"}
    if f.hypotheses:
        out["hypotheses"] = [x.model_dump() for x in f.hypotheses]
    if f.evidence_flags:
        out["uncertainty"] = [e.model_dump() for e in f.evidence_flags]
    if f.scope_check is not None:
        out["scope"] = f.scope_check.model_dump()
    if f.sources:
        out["sources"] = f.sources  # spec §5.4: variation sources of the cited statistics
    if f.source_flags:
        out["source_flags"] = [e.model_dump() for e in f.source_flags]
    return out


#: where an ad-hoc chart goes: None is the active workspace, "charts" the Charts page
ChartTarget = Literal["charts"] | None


def build_mcp(service: TelemetryService, ui_url: str) -> MCPServer:
    mcp = TelemetryMCP("telemetry-nerd", instructions=INSTRUCTIONS)
    mcp.pin = service.active.pinned

    def _target_scope(target: ChartTarget) -> AbstractContextManager[None]:
        return service.workspaces.in_charts() if target == "charts" else nullcontext()

    def _panel_url(panel_id: str, target: ChartTarget) -> str:
        """The panel's link; a Charts panel also brings the browser to it, as the user asked."""
        if target == "charts":
            url = f"{ui_url}/#/charts/{panel_id}"
            service.workspaces.reveal_charts_panel(panel_id, url)
            return url
        return f"{ui_url}/#/panel/{panel_id}"

    @mcp.tool()
    async def query(
        expr: str,
        start: str | None = None,
        end: str | None = None,
        step: str = "auto",
        source: str = "default",
        allow_nonmergeable: bool = False,
        question: str | None = None,
    ) -> str:
        """Fetch a query as a dataset of min/max/avg/count buckets: PromQL/MetricsQL, or an
        Elasticsearch/OpenSearch request body.

        question: optional, the question this data should answer; echoed back with the
        `show(dataset, question)` call that draws it (a panel needs its question).

        source: a name from source_list (default "default").
        start/end: `now`, `now-<dur>` (e.g. now-6h), epoch ms, or ISO-8601 with timezone.
        Omitted: start is the workspace's default range (the user sets it; now-1h unless set),
        end is now.
        step: `auto` (~600 buckets) or a duration like 30s, 1m, 5m.
        Name-template families (catalog entries like airflow_ti_finish_*_removed): write the template
        where a metric name goes to select every member; the text in the slot becomes the `dimension`
        label, so `sum by (dimension) (airflow_ti_finish_*_removed)` and fleet(by=["dimension"]) work.
        Range functions over a family (rate(...[5m])) need a victoriametrics source (keep_metric_names).
        Quantiles: write histogram_quantile(q, sum by (...) (rate(x[$__rate_interval])))
        as the WHOLE expression. It is evaluated per step (never rolled up) and each bucket
        carries n, the observations behind it; buckets with n < 10/(1-q) are flagged
        low_count. Wrapping a quantile in sum/avg/max/*_over_time is refused.
        The catalog also flags plain metrics it knows are pre-computed, non-mergeable
        statistics (a summary's own `quantile=` series, an exported `..._p99` gauge, median,
        MAD, IQR, truncated mean — see the mergeability table): aggregating those with
        avg/sum/min/max/*_over_time or a multi-series merge is refused the same way.
        `allow_nonmergeable=true` charts it anyway: the summary gets the caveat
        `nonmergeable_aggregation` and `summary.nonmergeable` {uses, explanation} (averaging
        pre-computed p90s across 24 hours overstated it by 68.5% in the canonical example —
        recompute from the merged histogram/raw data instead). Such a dataset still cannot go
        through fleet, compare_seasonal, analyze, spectrum or filter: those refuse a percentile.
        On a source whose jobs have different series intervals, a query is read at the coarsest
        series interval of the metrics it names (summary.series_interval says which and why;
        the source's coarsest job's when a metric's is unknown).
        $__rate_interval expands to 4 x series interval (the series interval is the scrape
        interval for scraped metrics), so the min/max of a bucket are of near-instant rates and
        a spike is not averaged away over the step; in a quantile it expands to max(4 x series
        interval, step + series interval). Prefer it over a fixed [1m]/[5m] as the query window
        of every rate (a query window spanning many steps cuts the effective n).

        Elasticsearch / OpenSearch sources: expr is the native request body (JSON), shown
        verbatim, with no time range in it (time is start/end/step; the adapter adds the
        date_histogram). Forms: {"query": {...}} alone = documents per second, e.g.
        {"query": {"query_string": {"query": "service.name:checkout AND NOT url.path:\"/healthz\""}}};
        "aggs" with ONE of value_count (a field's values per second), stats (mean/min/max and
        count per query bucket: latency, e.g. {"aggs": {"lat": {"stats": {"field":
        "event.duration"}}}}), percentiles with exactly one "percents" value (a quantile,
        TDigest-approximate, never rolled up); optionally inside ONE terms aggregation (one
        series per term; documents without the field are in no series unless terms sets
        `missing`; a too-small size is refused, never truncated). Query buckets are
        [t - step, t): a document on a boundary lands one bucket later than a Prometheus
        sample. An empty interior bucket reads as 0/s (caveat zero_is_no_documents). Rate forms
        carry no unit: pass unit (e.g. req/s) to show when you know it.
        Concurrency from access logs (not an ES aggregation; no terms grouping): {"query": ...,
        "aggs": {"l": {"in_flight": {"field": "event.duration", "unit": "ns", "timestamp":
        "end", "max_duration": "5m"}}}} = the number of requests in flight, exact time average
        (min/max) per query bucket, each document spanning its duration. unit (s|ms|us|ns) and
        timestamp (start: the time field marks the request's start; end: its completion, most
        access logs) are required, never guessed. It reads every document of the range plus
        max_duration: more than 100000 is refused (shorter range, narrower query), never
        sampled; requests longer than max_duration seen mark an undercount span; the
        assumptions (every request logged once, the newest buckets undercount) come back as
        source_warning caveats.

        Returns {dataset, summary}. The summary is compact; raw series stay on the server.
        """
        try:
            # pi-lens-ignore: python-sql-injection
            out = await service.query(
                expr, start, end, step, source, allow_nonmergeable=allow_nonmergeable
            )
            if question and question.strip():
                q = question.strip()
                out = {**out, "question": q,
                       "next": f"show(dataset={json.dumps(out['dataset'])}, "
                               f"question={json.dumps(q, ensure_ascii=False)})"}  # fmt: skip
            return _dump(out)
        except SourceError as e:
            raise _source_error(e) from e
        except ValueError as e:
            raise ToolError(str(e)) from e

    @mcp.tool()
    def spectrum(
        dataset: str, top: int = 3, min_period: str | None = None, max_period: str | None = None
    ) -> str:
        """Which periods does a time series contain (cron, GC, retries, diurnal cycles)?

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
        that appear or disappear over time."""
        try:
            return _dump(service.spectrum(dataset, top, min_period, max_period))
        except (NotFound, ValueError) as e:
            raise ToolError(str(e)) from e

    @mcp.tool()
    async def analyze(
        dataset: str,
        baseline_start: str | None = None,
        baseline_end: str | None = None,
        baseline: str = "window",
        baseline_cycles: int = 1,
        tz: str = "UTC",
    ) -> str:
        """Diagnose a time series in one call: is it stable, drifting, level-shifted, periodic,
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
        Draw it with show(dataset, question, mark="spc", windows=[{start, end}] = the baseline)."""
        try:
            if baseline != "window":
                if baseline_start or baseline_end:
                    raise ValueError(
                        f"baseline={baseline!r} is fetched separately: drop baseline_start/end"
                    )
                return _dump(
                    with_cite(
                        await service.analyze_reference(dataset, baseline, baseline_cycles, tz)
                    )
                )
            return _dump(
                with_cite(await service.analyze_profiled(dataset, baseline_start, baseline_end))
            )
        except SourceError as e:
            raise _source_error(e) from e
        except (NotFound, ValueError) as e:
            raise ToolError(str(e)) from e

    @mcp.tool()
    async def compare_seasonal(
        dataset: str,
        cycles: list[str] | None = None,
        tz: str = "UTC",
        exclude: list[str] | None = None,
        threshold: float | None = None,
    ) -> str:
        """Is now unusual for this time of day / week? Compares the dataset's time range with the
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
        special cause back then, user-excluded = undetermined."""
        try:
            return _dump(
                with_cite(
                    await service.compare_seasonal(
                        dataset, cycles, tz, exclude, threshold=threshold
                    )
                )
            )
        except SourceError as e:
            raise _source_error(e) from e
        except (NotFound, ValueError) as e:
            raise ToolError(str(e)) from e

    @mcp.tool()
    async def check_littles_law(
        binding: str | None = None,
        arrival_rate: str | None = None,
        latency: str | None = None,
        concurrency: str | None = None,
        by: list[str] | None = None,
        start: str = "now-6h",
        end: str = "now",
        window: str = "auto",
        warmup: str | None = None,
        latency_unit: str | None = None,
        arrivals: str = "auto",
        matchers: str | None = None,
        source: str = "default",
        concurrency_source: str | None = None,
        detail: bool = False,
        group: str | None = None,
    ) -> str:
        """Is measured mean concurrency L consistent with throughput x mean latency (L = λ·W)?

        Signals: `binding` = the key of a littles_law binding (catalog_bind / catalog_relations;
        its join_on is the default `by`), or the roles directly (they override the binding):
        arrival_rate = a request counter (or a histogram's _count); latency = the histogram or
        summary base name with _sum/_count (W = rate(_sum)/rate(_count), a MEAN; a percentile-only
        latency is refused with a hint); concurrency = the in-flight gauge. Metric names or
        selectors `name{job="api"}`; the check writes the rates and `sum by (by)`.
        matchers: label matchers ANDed into every role's selector (PromQL sources), e.g.
        `service="checkout"`: scopes the check to one service; they appear in the datasets'
        expressions, so a finding's claim scope reads them.
        concurrency_source: the source the concurrency gauge is read from (default `source`).
        Elasticsearch / OpenSearch access logs give arrivals and latency; concurrency is an
        aggregate, so it is read as its own query from any source: source=<the ES source>, arrival_rate = a query with no aggs (documents per second, e.g.
        {"query": {"query_string": {"query": "service.name:checkout"}}}), latency = the same
        query with a stats aggregation on the duration field ({"query": ..., "aggs": {"lat":
        {"stats": {"field": "event.duration"}}}}; W = its mean), concurrency = the in-flight
        gauge name and concurrency_source = the Prometheus source it lives in, or a stats query
        on an in-flight field of an ES source (its mean per step is L, so the field must hold
        the TOTAL in flight, not one instance's share), or the in_flight form (L derived from
        access-log documents' durations; see query) from a source independent of the arrival and
        latency signals: from the signals' own ES source it is refused as circular (L, λ and W
        of one set of requests agree by construction). by across two sources: an entry is a
        name both share or `<signals name>=<concurrency label>`, e.g. by=["host.name=instance"]
        groups the ES queries by the field host.name (the check adds the terms aggregation; do
        not write one) and the gauge by the label instance; groups join on equal values (stated
        as an assumption; values spelled differently show as `unmatched`). by is refused when
        the concurrency is an ES query; binding is refused on an ES source; latency_unit comes
        from the field's catalog unit (mapping meta.unit) when known.
        window: judged span (default ~range/12); warmup: excluded from the start (e.g. "10m");
        sub-steps and tiles are whole series intervals: on a source whose jobs differ, the
        coarsest of the four signals' metrics' (series_interval says which and why).
        latency_unit: s|ms|us|ns when the catalog does not know it (else ASSUMED s, flagged);
        arrivals: auto|arrivals|completions — what the counter counts (stated in assumptions).
        Result leads with `summary` (text: special-cause windows when any — the verdict answers
        only whether L = λW holds overall, so `consistent` + promoted windows is not "nothing
        happened" — then discrepancy, verdict, warnings), `discrepancy` (L − λW
        and L/(λW) − 1, whole range and per window, with the MEASUREMENT interval: gauge sampling
        floored by a Poisson-occupancy process, steady-state edge straddle, counter scrape timing,
        rate lookback bound when counters are read with rate() (on VictoriaMetrics they are read as
        increase() tiles ending at the gauge's scrapes: no lookback) — the counts' Poisson noise is not
        in it; windows are anchored at `start`), `verdict`,
        `classification` and `warnings`. Sources: measurement system (the interval; a systematic
        offset over most windows), common cause (`common_cause`: at N requests/window L and λW
        fluctuate ±X%; the windows' own spread; a load-peak window inside it is "not a signal by
        itself"), special cause (transient windows beyond both, with `phase` peak|drain|other and
        load context; and load-peak windows in `classification.promoted`, promoted on evidence
        of leaving steady state — backlog growth, W rising across consecutive windows, growth
        across repeated peaks; own 5% FWER — with `reason` and numbers). Verdict: consistent | L_high / L_low (a
        systematic offset: time outside the latency timer, stuck/leaked requests, latency on a
        subset / concurrency missing instances, gauge missing bursts, latency on a superset) |
        inconsistent_in_windows (transients only); ≤5% false alarms overall. No concurrency
        signal: the check says it cannot be done. `variation` lists the labelled findings.
        `total` is the
        ungrouped view; `groups` per `by` value; `unmatched` = groups missing from a signal
        (localises a missing instance). `assumptions` (steady state, arrivals vs completions,
        label sets, units, alignment, warm-up, gauge sampling) each ok/assumed/flagged. Each
        group's `evidence` statistics go to finding_create as is. Draw: show(<datasets.concurrency>,
        question, mark="littles").
        Compact by default: the total and every flagged group (not consistent, flagged/transient
        windows, promoted peaks) in full minus consistent windows' rows; other groups one row
        each in `groups` (`group_columns`; at most 10, flagged first, the rest counted in
        `other_groups`). detail=true: everything (large with many groups); group="pod=x": that
        group in full (`group`)."""
        try:
            out = await service.check_littles_law(
                source=source, concurrency_source=concurrency_source, binding=binding,
                arrival_rate=arrival_rate, latency=latency,
                concurrency=concurrency, by=by, start=start, end=end, window=window,
                warmup=warmup, latency_unit=latency_unit, arrivals=arrivals, matchers=matchers,
            )  # fmt: skip
            if detail:
                return _dump(with_cite(out))
            res = littles_compact(out, group)
            service.datasets.record_statistics(littles_statistics(res))
            return _dump(with_cite(res))
        except SourceError as e:
            raise _source_error(e) from e
        except (NotFound, ValueError) as e:
            raise ToolError(str(e)) from e

    @mcp.tool()
    def fleet(
        dataset: str,
        by: list[str] | None = None,
        scale: str = "auto",
        normalise: str = "none",
        band_window: int | None = None,
    ) -> str:
        """Analyse many series of one metric as a group (a fleet: pods, nodes, instances) instead
        of drawing them as lines: spread across members per step, outlying members, churn.

        Band (`band`, the panel's default view): a stable SPC reference, per-step median +-
        2 / 3 sigma, sigma = the pooled robust sigma the outlier tests use (+-6 steps; log
        scale: multiplicative; per behaviour group when split); the dashed flag line is the
        tests' single-step bar (approximate), `outside_3sigma_unflagged` counts member-steps
        beyond 3 sigma the family-wise tests did not flag against the ~0.27% a normal fleet
        gives (zones are for reading, flags come only from the tests), and `widening` lists
        steps where more members lie beyond 3 sigma than chance gives (common cause). Spread (`spread`,
        the panel's quantile view): median, quartiles, 10/90% and min/max across the members
        that reported at each step (descriptive; missing members reduce n, never imputed; drawn
        with missing-member bounds), n per step and missing share. Outliers are judged against the OTHER members (leave-one-out median / MAD),
        robust to the outliers themselves, by: level (consistently off), change (drifting or
        shifted over the time range) and excursions (spikes, 5- and 15-step episodes). Family-wise
        error 1% across members, tests and steps (Bonferroni); heavy-tailed noise is detected
        and thresholds follow the fleet's own peaks. Each outlier: member labels, kind
        (persistent | drifting | shifted | transient), direction, score (>= 1 = beyond the
        threshold), since (start of the current deviation; since_window_start = at least
        since the time range began), effect (ratio or difference with 99% interval, from n_eff),
        transient episodes (sustained vs momentary relative to the autocorrelation time; a
        level or change outlier may also carry episodes beyond its own level, `calibrated:
        false`: a lead, not a finding) and
        an `evidence` statistic for finding_create. Churn: members that appeared or stopped
        reporting (state silent = may be the sick one; marked_stale = the source's staleness marker). Unknown spans
        (failed fetches) leave n and alive; partial buckets are flagged on members/episodes;
        `located` caveats carry where = {series, spans}. Heterogeneous fleets (> 10% named) are
        split into behaviour groups when a SigClust test supports it (`clusters`: k, the label
        that explains them, per-group outliers tagged `cluster`).
        by: label names that identify members (must be unique per series; default: the labels
        that vary). scale: auto (log = ratios when every value > 0) | log | linear.
        normalise: none | member (each member relative to its own median: compares shapes of
        members with different sizes; the level test is off). band_window: odd steps, 13 (the
        tests' pool, default) to min(steps, 121); larger pools sigma wider and smooths the
        centre by a moving median for a calmer band (flags unchanged). Ranges over 1440 steps are
        merged per member first by the dataset's merge kind (`conditions`: mergeable_over_time);
        not applicable for a ratio or unknown-kind expression (shorter range or coarser step).
        Refused on percentile series (median of p99s is not the
        fleet p99), distributions, raw counters, < 5 members, members with different units.
        Sources (`variation`, `source`): the spread = common cause; behaviour groups = systemic
        structure (common cause); outliers = special cause (undetermined when they rest on
        partial buckets); churn, missing / unknown members = measurement system (a silent
        member: undetermined). Draw with show(dataset, question, mark="fleet")."""
        try:
            return _dump(with_cite(service.fleet(dataset, by, scale, normalise, band_window)))
        except (NotFound, ValueError) as e:
            raise ToolError(str(e)) from e

    @mcp.tool(name="filter")
    def filter_tool(
        dataset: str, kind: str, period: str, reason: str, period_hi: str | None = None
    ) -> str:
        """Derive a filtered dataset: kind lowpass | highpass | bandpass (Gaussian, zero-phase).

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
        it fails with compute_unavailable."""
        try:
            return _dump(service.filter(dataset, kind, period, reason, period_hi))
        except (NotFound, ValueError) as e:
            raise ToolError(str(e)) from e

    @mcp.tool()
    async def query_distribution(
        selector: str,
        by: list[str] | None = None,
        start: str = "now-1h",
        end: str = "now",
        step: str = "auto",
        source: str = "default",
    ) -> str:
        """Fetch a histogram as a distribution dataset: counts per value bucket per step.

        selector: the histogram metric with label filters, no functions:
          classic   http_server_request_duration_seconds_bucket{job="api"}   (le buckets)
          VictoriaMetrics  x_bucket{...}                                      (vmrange buckets)
          native    traces_spanmetrics_latency{service="checkout"}           (no _bucket suffix)
        by: labels kept as separate series (e.g. ["cloud_region"]); all others are summed.
        Counts are increase() over a query window equal to the query step (tiles; never from
        quantiles), so they add up over time and across adjacent buckets. step: auto (~300
        columns), never shorter than two series intervals (the selector's own on a source whose
        jobs differ: summary.series_interval).

        Elasticsearch / OpenSearch: the request body with ONE histogram aggregation, e.g.
        {"query": {...}, "aggs": {"lat": {"histogram": {"field": "event.duration",
        "interval": 25}}}}; group with by (one field: terms, 2+ fields: composite), not in
        the selector's aggs. Its buckets are
        chosen by the query (interval, offset), edges [lo, hi): re-query with a smaller
        interval for more detail. Counts are doc_count per query bucket (exact).

        Returns {dataset, summary}: n per series, columns with/without data, low-n columns,
        the bucket scheme (the resolution limit) and the BUCKET holding p50/p90/p99 where n
        is large enough. Draw it with `show` (heatmap), or `show(mark="histogram",
        windows=[...])` to compare time ranges.
        """
        try:
            return _dump(
                await service.query_distribution(selector, by or [], start, end, step, source)
            )
        except SourceError as e:
            raise _source_error(e) from e
        except ValueError as e:
            raise ToolError(str(e)) from e

    @mcp.tool()
    def fraction_over(
        dataset: str,
        x: float,
        start: str | None = None,
        end: str | None = None,
        by_series: bool = False,
    ) -> str:
        """What fraction of observations exceeded x? From a distribution dataset (query_distribution).

        x in the metric's unit (e.g. 0.25 for 250 ms). start/end: optional time range (default the
        whole dataset); it snaps outward to whole steps. Counts are merged across series by
        summing (additive) unless by_series=true.
        Exact when x is a source bucket edge; otherwise `fraction` is [min, max] bounded by the
        bucket containing x (`inside_bucket`), never interpolated. `ci95` is the Wilson interval
        for sampling noise. n is the number of observations; `low_count` means too few to trust.
        Each series carries an `evidence` statistic you can pass to finding_create as is.
        On query-chosen buckets (Elasticsearch, [lo, hi) edges) the answer is the fraction at
        or above x: compare is ">=" (">" otherwise).
        """
        try:
            return _dump(service.fraction_over(dataset, x, start, end, by_series))
        except (NotFound, ValueError) as e:
            raise ToolError(str(e)) from e

    @mcp.tool()
    async def source_connect(
        name: str,
        url: str | None = None,
        grafana: str | None = None,
        uid: str | None = None,
        flavor: str = "prometheus",
        resolution: str = "auto",
        auth_env: str | None = None,
        auth_file: str | None = None,
        auth_scheme: str = "bearer",
        auth_region: str | None = None,
        oauth_authorize_url: str | None = None,
        oauth_token_url: str | None = None,
        oauth_client_id: str | None = None,
        oauth_client_secret_env: str | None = None,
        oauth_scopes: list[str] | None = None,
        oauth_flow: str = "authorization_code",
        max_concurrency: int = 4,
        min_interval: str = "0s",
        timeout: str = "30s",
        replace: bool = False,
        profile_source: str | None = None,
        timezone: str = "UTC",
        index_pattern: str | None = None,
        time_field: str | None = None,
    ) -> str:
        """Connect a source at runtime (no daemon restart): Prometheus-compatible (Prometheus,
        Thanos, Mimir, VictoriaMetrics) or an Elasticsearch / OpenSearch cluster.

        Public demo sources connect by name alone, e.g. source_connect(name="grafana-play"):
        url, flavor, resolution (series interval) and politeness come from the registry (see public_sources);
        only `replace` applies then. The registry also holds the user's own entries
        (~/.config/telemetry-nerd/sources.toml or $TN_SOURCES_FILE, same schema), e.g. a
        workshop's or a team's sources: when the user names one, connect it by name. A registry
        source behind a Grafana
        proxy can be pointed at another Grafana with the same datasource uid:
        source_connect(name=..., grafana="http://127.0.0.1:8088/grafana") (a local copy).
        Give `url` to connect anything else.
        url: API base without /api/v1, e.g. http://prometheus:9090, a VictoriaMetrics
        /select/0/prometheus path, or a Grafana datasource proxy
        https://<grafana>/api/datasources/proxy/uid/<uid>.
        grafana + uid: connect a datasource you found with source_discover_grafana (e.g.
        source_connect(name="play-mimir", grafana="https://play.grafana.org",
        uid="grafanacloud-prom")), without building the proxy url yourself. For a Prometheus-
        compatible datasource, the datasource's own buildinfo (through Grafana's proxy)
        decides `flavor` (e.g. VictoriaMetrics -> victoriametrics); the given `flavor`
        argument is ignored. For an Elasticsearch/OpenSearch datasource, index_pattern and
        time_field are read from the datasource's own Grafana config (jsonData.database /
        jsonData.timeField) instead of being probed, and queries go through Elasticsearch's
        `_msearch` endpoint, which is all some Grafana ES/OpenSearch proxies (e.g. CERN's
        monit-grafana-open) pass through - a raw `_search` gets 403'd there. Grafana cannot
        always tell Elasticsearch and OpenSearch apart, so this defaults to "elasticsearch"
        when unsure. Mutually exclusive with url.
        flavor: "victoriametrics" (MetricsQL rollup), "prometheus" (also works on VM, Thanos,
        Mimir), "elasticsearch" or "opensearch" (one adapter serves both; flavor only changes how
        the version is read); ignored when grafana+uid detect it.
        Elasticsearch / OpenSearch: url = the cluster base URL (e.g. https://es.example:9200, or
        a reverse-proxy path prefix); index_pattern (required) = the indices this source reads,
        e.g. "access-logs-*" (lowercase; a comma-separated list may use *; never bare * or
        _all); time_field (required, no default) = the date field documents are bucketed by,
        e.g. "@timestamp". resolution: the finest query step accepted (default 1s; documents have
        no series interval). Through Grafana (grafana+uid), index_pattern/time_field are
        detected automatically instead (see above).
        resolution: the series interval. "auto" (default): measured from the sample spacing
        (median spacing per job, i.e. the scrape interval for scraped metrics; the coarsest
        job's when they differ), re-measured by source_learn; or
        a duration (e.g. 15s, 60s) that overrides the measurement. source_status shows both.
        Secrets: NEVER pass a token. Ask the user to put it in a file (auth_file, absolute
        path; picked up immediately) or an env var of the daemon (auth_env, the variable
        NAME; needs a daemon restart if set later).
        auth_scheme: bearer | basic ("user:pass") | apikey (an Elasticsearch API key as
        Elasticsearch/Kibana hand it out, the encoded id:api_key, sent as "ApiKey <key>") |
        sigv4 (Amazon OpenSearch Service only). With grafana+uid, this is Grafana's own token
        (the proxy forwards it); it needs access to that datasource.
        sigv4: AWS SigV4 request signing for Amazon OpenSearch Service. Takes no auth_env/
        auth_file - credentials come from the daemon's standard AWS credential chain
        (AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY/AWS_SESSION_TOKEN, the shared config/
        credentials files, or an instance/task role) - but needs auth_region (e.g. "us-east-1").
        Each request is signed individually; there is no static token to inspect.
        OAuth (interactive SSO login, e.g. Okta): give oauth_authorize_url, oauth_token_url,
        oauth_client_id (and oauth_client_secret_env / oauth_scopes if the IdP app needs
        them) instead of auth_env/auth_file. The first source_connect call drives an
        interactive login (it returns once you, the user, finish logging in at the URL
        Claude shows you) and then connects; mutually exclusive with auth_env/auth_file.
        oauth_flow: "authorization_code" (default, interactive SSO login) or
        "client_credentials" (machine-to-machine: no browser, requires oauth_client_secret_env).
        Politeness for shared/public servers: lower max_concurrency, set min_interval
        (e.g. 500ms), raise timeout (e.g. 60s).
        profile_source: name of another source with downsampled data of the same series (e.g. a
        Thanos downsample-1h datasource, connected with resolution=1h); long-time-range operating
        profiles are read from it.
        timezone: IANA timezone (e.g. Europe/Berlin) the operating profile counts hour-of-day and
        hour-of-week in. Set it where load follows people (business hours, DST shifts); default UTC.
        The source is probed before it is saved; it persists across daemon restarts.
        Returns {source, status} (plus {backend} when detected via grafana+uid).
        """
        if oauth_authorize_url is not None and (auth_env is not None or auth_file is not None):
            raise ToolError("pass either oauth_* or auth_env/auth_file, not both")
        other_oauth_args = {
            "oauth_token_url": oauth_token_url,
            "oauth_client_id": oauth_client_id,
            "oauth_client_secret_env": oauth_client_secret_env,
            "oauth_scopes": oauth_scopes,
        }
        if oauth_authorize_url is None and any(v is not None for v in other_oauth_args.values()):
            given = ", ".join(k for k, v in other_oauth_args.items() if v is not None)
            raise ToolError(f"{given} given without oauth_authorize_url: pass all OAuth params")
        oauth = None
        if oauth_authorize_url is not None:
            oauth = {
                "authorize_url": oauth_authorize_url,
                "token_url": oauth_token_url,
                "client_id": oauth_client_id,
                "client_secret_env": oauth_client_secret_env,
                "scopes": oauth_scopes or [],
                "flow": oauth_flow,
            }
        auth = oauth or _auth_ref(auth_env, auth_file, auth_scheme, auth_region)

        politeness = {
            "max_concurrency": max_concurrency,
            "min_interval_ms": parse_duration(min_interval),
            "timeout_s": parse_duration(timeout) / 1000,
        }

        def spec(source_url: str, source_flavor: str) -> SourceSpec:
            return SourceSpec.model_validate(
                {
                    "name": name,
                    "url": source_url,
                    "flavor": source_flavor,
                    "resolution_ms": None if resolution == "auto" else parse_duration(resolution),
                    "auth": auth,
                    "politeness": politeness,
                    "profile_source": profile_source,
                    "timezone": timezone,
                    "index_pattern": index_pattern,
                    "time_field": time_field,
                }
            )

        try:
            preset = PUBLIC_SOURCES.get(name)
            if (
                preset is not None
                and grafana is not None
                and url is None
                and uid is None
                and preset.grafana_url is not None
            ):  # a registry source at another Grafana (e.g. a local copy)
                return _dump(await service.source_connect(preset.to_spec(grafana), replace=replace))
            if grafana is not None:
                if url is not None:
                    raise ToolError("pass either grafana+uid or url, not both")
                if uid is None:
                    raise ToolError(
                        "grafana needs uid: see source_discover_grafana(url=...) for datasource uids"
                    )
                if uid != uid.strip() or "/" in uid:
                    raise ToolError(
                        f"uid {uid!r} looks malformed: no leading/trailing whitespace or '/' "
                        "(see source_discover_grafana(url=...) for datasource uids)"
                    )
                datasource_url = proxy_url(grafana, uid)
                oauth_headers = None
                static_auth = None
                if oauth is not None:
                    service.check_connectable(name, replace=replace)
                    oauth_ref = OAuthRef.model_validate(oauth)
                    await service.ensure_oauth_login(
                        oauth_ref, name, datasource_url, actor="claude"
                    )
                    provider = TokenProvider(oauth_ref, name, datasource_url, service.data_dir)
                    try:
                        oauth_headers = await provider.headers()
                    finally:
                        await provider.aclose()
                elif auth:
                    static_auth = AuthRef.model_validate(auth)
                # best-effort: list the datasources to see if `uid` is an Elasticsearch/
                # OpenSearch type (a materially different code path, _msearch through the
                # proxy); a listing failure (e.g. a token scoped only to the proxy, not to
                # the datasources API) falls back to the Prometheus-compatible path below,
                # same as probe_backend's own best-effort fallback.
                es_datasource = None
                try:
                    datasources = await discover_datasources(
                        grafana, static_auth, oauth_headers=oauth_headers
                    )
                    ds = next((d for d in datasources if d.uid == uid), None)
                    if ds is not None and ds.type in ES_TYPES:
                        es_datasource = ds
                except SourceError:
                    pass
                if es_datasource is not None:
                    if es_datasource.index_pattern is None or es_datasource.time_field is None:
                        raise ToolError(
                            f"Grafana datasource {uid!r} is Elasticsearch/OpenSearch but its "
                            "jsonData has no database/timeField configured; connect directly "
                            "instead: source_connect(url=..., flavor='elasticsearch', "
                            "index_pattern=..., time_field=...)"
                        )
                    # Grafana does not reliably distinguish Elasticsearch from OpenSearch in
                    # jsonData outside the (uncommon) community opensearch plugin id; default
                    # to elasticsearch when unsure (see GrafanaDatasource.index_pattern).
                    es_flavor = (
                        "opensearch"
                        if es_datasource.type == "grafana-opensearch-datasource"
                        else "elasticsearch"
                    )
                    es_spec = SourceSpec.model_validate(
                        {
                            "name": name,
                            "url": datasource_url,
                            "flavor": es_flavor,
                            "resolution_ms": (
                                None if resolution == "auto" else parse_duration(resolution)
                            ),
                            "auth": auth,
                            "politeness": politeness,
                            "profile_source": profile_source,
                            "timezone": timezone,
                            "index_pattern": es_datasource.index_pattern,
                            "time_field": es_datasource.time_field,
                            "grafana_proxy": True,
                        }
                    )
                    out = await service.source_connect(es_spec, replace=replace)
                    return _dump({**out, "backend": es_flavor})
                backend, detected_flavor = await probe_backend(
                    datasource_url, static_auth, oauth_headers=oauth_headers
                )
                out = await service.source_connect(
                    spec(datasource_url, detected_flavor), replace=replace
                )
                return _dump({**out, "backend": backend})
            if url is None:
                entry = PUBLIC_SOURCES.get(name)
                if entry is None:
                    raise ToolError(
                        f"no url given and {name!r} is not a public source "
                        f"(known: {', '.join(sorted(PUBLIC_SOURCES))})"
                    )
                return _dump(await service.source_connect(entry.to_spec(), replace=replace))
            return _dump(await service.source_connect(spec(url, flavor), replace=replace))
        except ValidationError as e:
            raise _fail(e) from e
        except SourceError as e:
            raise _source_error(e) from e
        except ValueError as e:
            raise ToolError(str(e)) from e

    @mcp.tool()
    async def source_discover_grafana(
        url: str,
        auth_env: str | None = None,
        auth_file: str | None = None,
        auth_scheme: str = "bearer",
    ) -> str:
        """List datasources exposed by a Grafana instance, e.g. https://play.grafana.org or
        https://grafana.wikimedia.org, so you can connect one by uid with
        source_connect(name=..., grafana=url, uid=...).

        Without auth_env/auth_file: /api/frontend/settings, what an anonymous visitor's own
        browser loads (what it contains depends on the instance's anonymous-access setting).
        With a Grafana API token or service account token (auth_env/auth_file, NEVER pass
        the token itself; auth_scheme: bearer | basic): /api/datasources, the authoritative
        list, including datasources hidden from anonymous users.
        Each datasource: uid (pass to source_connect), name, type (Grafana's plugin id),
        is_default, backend_hint (Grafana's own unverified jsonData.prometheusType, e.g.
        Mimir/Thanos/Cortex, when an admin set it), and supported. supported=false
        datasources (Loki, InfluxDB, Elasticsearch, ...) are listed but cannot be connected
        (see telemetry-nerd-sgb). The actual backend/flavor
        (Prometheus/Thanos/Mimir/VictoriaMetrics) is only established once connected:
        source_connect(grafana=..., uid=...) asks the datasource's own buildinfo.
        """
        try:
            auth = _auth_ref(auth_env, auth_file, auth_scheme)
            datasources = await discover_datasources(
                url, AuthRef.model_validate(auth) if auth else None
            )
            return _dump(
                {"grafana_url": url.rstrip("/"), "datasources": [d.describe() for d in datasources]}
            )
        except ValidationError as e:
            raise _fail(e) from e
        except SourceError as e:
            raise _source_error(e) from e

    @mcp.tool()
    async def source_discover_kibana(
        url: str,
        auth_env: str | None = None,
        auth_file: str | None = None,
        auth_scheme: str = "bearer",
    ) -> str:
        """List index patterns a Kibana instance knows about, so you can connect the
        underlying Elasticsearch/OpenSearch cluster directly with
        source_connect(url=<the ES/OpenSearch url, not this Kibana url>,
        flavor="elasticsearch", index_pattern=..., time_field=...).

        Discovery only: this never queries through Kibana itself - the Query DSL queries
        telemetry-nerd runs always go straight to Elasticsearch/OpenSearch (there is no
        Kibana-proxied query path; see telemetry-nerd-sgb). Kibana is consulted only to
        learn what index patterns exist and which time field each one is configured with.
        Reads Kibana's saved-objects API (/api/saved_objects/_find?type=index-pattern),
        which inlines the configured time field; Kibana's newer /api/data_views list
        endpoint omits it, so saved-objects was picked instead even though it is Kibana's
        older, deprecated-but-still-served API.
        Each entry: id, title (the index pattern string, e.g. "logs-*", pass as
        index_pattern), and time_field when Kibana has one configured (pass as time_field;
        when absent you still need to supply one yourself to source_connect).
        Auth: same convention as source_discover_grafana (auth_env/auth_file, NEVER the
        secret itself; auth_scheme: bearer | basic | apikey).
        """
        try:
            auth = _auth_ref(auth_env, auth_file, auth_scheme)
            patterns = await discover_index_patterns(
                url, AuthRef.model_validate(auth) if auth else None
            )
            return _dump(
                {
                    "kibana_url": url.rstrip("/"),
                    "index_patterns": [p.describe() for p in patterns],
                }
            )
        except ValidationError as e:
            raise _fail(e) from e
        except SourceError as e:
            raise _source_error(e) from e

    @mcp.tool()
    def public_sources() -> str:
        """Public demo/test sources you can connect by name with source_connect(name=...):
        backend, flavor, politeness limits (concurrency, min interval, timeout, max query
        range) and suggested use. None is connected until you ask. They are shared servers
        run by third parties: interactive volume only, narrow queries, never broad scans."""
        return _dump({"sources": [e.describe() for e in PUBLIC_SOURCES.values()]})

    @mcp.tool()
    def source_list() -> str:
        """Connected sources: name, url, flavor, resolution (series interval), auth reference (never the
        secret), politeness, whether it is live or broken (e.g. its secret is missing)."""
        return _dump({"sources": service.source_list()})

    @mcp.tool()
    async def source_status(name: str) -> str:
        """Probe a source now: {reachable, latency_ms, application?, version?, resolution} or
        {reachable: false, error, hint}. resolution: the source's series interval (the
        finest query step worth reading), its origin (learned from sample spacing | configured |
        assumed) and the spacing measured per job."""
        try:
            return _dump(await service.source_status(name))
        except SourceError as e:
            raise _source_error(e) from e

    @mcp.tool()
    async def source_disconnect(name: str) -> str:
        """Remove a runtime source. Existing datasets and panels keep working."""
        try:
            await service.source_disconnect(name)
        except SourceError as e:
            raise _source_error(e) from e
        return _dump({"disconnected": name})

    @mcp.tool()
    async def source_learn(source: str = "default") -> str:
        """Discover a source's metrics and learn what is cheap to know (declared metadata, naming
        conventions, knowledge packs for node_exporter/Kubernetes). Slow on huge sources (it lists
        every metric name); run it once per source, then use catalog_search. Returns counts,
        caveats and `families`: name groups (metrics sharing a prefix, least-reviewed first;
        catalog_family(family=<name>) lists one's metrics); `name_template_families` counts the
        name-template families. Which services report which families: `entities`."""
        try:
            out = await service.learn(source, "claude")
            templates = out.pop("families", 0)
            return _dump(
                {
                    **out,
                    "name_template_families": templates,
                    "families": service.ws.catalog_overview(source),
                    "next": "catalog_family(family=<a families[].family>) lists its metrics; "
                    "catalog_search(query=<words>) matches names and descriptions; "
                    'entities(kind="service") lists the services and the families each reports',
                }
            )
        except SourceError as e:
            raise _source_error(e) from e

    @mcp.tool()
    def catalog_search(
        query: str | None = None,
        prefix: str | None = None,
        needs_review: bool = False,
        limit: int = 50,
        source: str = "default",
    ) -> str:
        """Find catalogued metrics. `query` matches name or description; `prefix` is a name
        prefix (a family, e.g. node_cpu). `needs_review` keeps metrics nobody has interpreted yet
        (no role from pack/claude/user) or whose claims conflict. Metrics this workspace already
        queried come first (hot). Rows carry the winning type/unit/role/bounds and their origin.
        A genuinely empty result (no match at all, not even partial) that still reads like a
        USE/RED/Little's law role (telemetry-nerd-012: "latency", "errors", "queue depth", ...)
        carries `suggest_instrumentation`: candidate roles, the metric name/type to add, and
        `where` to add it. Not evidence the signal is absent (see the note); check `entities`
        and `binding_suggest` before assuming nothing already covers it."""
        try:
            return _dump(service.ws.catalog_search(source, query, prefix, needs_review, limit))
        except (NotFound, ValueError) as e:
            raise _fail(e) from e

    @mcp.tool()
    def catalog_context(
        files: list[dict[str, str]], dry_run: bool = False, source: str = "default"
    ) -> str:
        """Teach the catalog what the repo, docs and dashboards say about this source's metrics.
        You read the files (rg/ast-grep to find them), send `files` as [{path, text}] (<= 50 files,
        <= 1 MB each; the daemon reads nothing itself). Extracted deterministically: Python
        prometheus_client and OpenTelemetry registrations, Go prometheus/OpenTelemetry, JS/TS
        OpenTelemetry, Grafana dashboard JSON (panel unit and description for single-metric panels),
        markdown metric tables, and the pipeline between code and source: OpenTelemetry Collector
        configs (metricstransform renames/scales, simple transform/OTTL renames and units,
        prometheus exporter namespace and add_metric_suffixes) and Prometheus relabel renames of
        __name__. A code definition then finds its renamed series (lower confidence, the rules cited).
        Names built at runtime are skipped and reported, never guessed.
        Writes origin=context claims (description, type, unit) with a file:line citation for metrics
        this source has; they rank below measured behaviour, Claude and the user. If one disagrees
        with what the source declares, a pack or a scan, a finding is filed. Returns matched
        metrics, `unmatched` definitions (in code, not in this source: a lead), skipped files.
        dry_run=true previews without writing."""
        try:
            return _dump(service.ws.catalog_context(source, files, dry_run, "claude"))
        except (NotFound, ValueError) as e:
            raise _fail(e) from e

    @mcp.tool()
    def catalog_family(
        template: str | None = None,
        action: str | None = None,
        basis: str | None = None,
        source: str = "default",
        family: str | None = None,
    ) -> str:
        """Metric families, two kinds. A NAME GROUP is metrics sharing a name prefix, as
        source_learn's `families` lists them (rpc_server, http_server, node_cpu):
        catalog_family(family="rpc_server") returns its metrics. A NAME-TEMPLATE family encodes a
        dimension in the name (airflow_ti_finish_*_removed); decide one: `confirm` (its members
        really do share a metric) or `split` (unrelated metrics: dissolve it for good), e.g.
        catalog_family(template="airflow_ti_finish_*_removed", action="confirm", basis="members
        differ only in the task name"). No arguments LISTS both kinds (undecided templates first).
        `family` is an alias of `template`; `source` defaults to "default". Deciding needs a
        `basis`; you cannot change a family the user confirmed."""
        try:
            template = template or family
            known = service.ws.families_list(source)
            names = {f["template"] for f in known}
            usage = (
                'catalog_family(family="<a name group>") lists its metrics; '
                'catalog_family(template="<one of families[].template>", '
                'action="confirm"|"split", basis="what you checked") decides a template'
            )
            if not action:
                if template in names:
                    return _dump(service.ws.family_members(source, template))
                if template:
                    group = service.ws.catalog_name_group(source, template)
                    if group["metrics"]:
                        return _dump(group)
                return _dump(
                    {
                        "families": known,
                        "name_groups": service.ws.catalog_overview(source, top=100),
                        "usage": usage,
                    }
                    | (
                        {
                            "note": f"no name group or name-template family {template!r} in "
                            f"source {source!r} (searched {len(names)} templates and the name "
                            "prefixes of every catalogued metric). The catalog holds what "
                            "source_learn saw; it is not evidence that a signal is absent: "
                            "try catalog_search with words, or `entities`."
                        }
                        if template
                        else {}
                    )
                )
            if not template:
                raise ValueError("name the family: template=<one of families[].template>")
            if not basis or not basis.strip():
                raise ValueError("basis is required: one line saying what you checked")
            if template not in names:
                near = sorted(t for t in names if template.strip("*_") in t)
                if not near and service.ws.catalog_name_group(source, template)["metrics"]:
                    raise ValueError(
                        f"{template!r} is a name group (a shared prefix), not a name-template "
                        "family: there is nothing to confirm or split. List its metrics with "
                        f'catalog_family(family="{template}")'
                    )
                raise NotFound(
                    f"no family {template!r} on {source!r}; "
                    f"{'did you mean ' + repr(near[:5]) if near else 'list them with no arguments'}"
                )
            return _dump(
                service.ws.catalog_family_decide(
                    source, template, action, "claude", "claude", basis=basis.strip()
                )
            )
        except (NotFound, ValueError) as e:
            raise _fail(e) from e

    @mcp.tool()
    def catalog_get(metric: str, source: str = "default") -> str:
        """One metric's full catalog entry: resolved fields and every competing claim with its
        origin, confidence and basis, plus the fields where claims disagree."""
        try:
            e = service.ws.catalog_entry(source, metric)
            rels = service.ws.catalog_relations(source, metric)
            return _dump(
                {
                    "relations": [_rel_dict(r) for r in rels["relations"]],
                    "bindings": [_bind_dict(b) for b in rels["bindings"]],
                    **e.model_dump(exclude={"fields"}),
                    "resolved": {f: c.value for f, c in e.fields.items()},
                    "conflicts": {
                        f: [c.model_dump() for c in cs] for f, cs in e.conflicts().items()
                    },
                }
            )
        except (NotFound, ValueError) as e:
            raise _fail(e) from e

    @mcp.tool()
    def catalog_write(claims: list[dict[str, Any]], source: str = "default") -> str:
        """Record what you have learned about metrics, up to 200 claims per call. Each claim:
        {metric, field, value, confidence, basis}. field is one of type, unit, bounds (physical
        limits: ≥0, [0,1], [0,100], none, or any numeric [lo,hi], ≥lo, ≤hi such as [100,599]),
        additivity_series, additivity_time, role, description, histogram_family, thresholds ([{value, label,
        tone bad|warn|info}]: known good/bad lines such as an SLO, drawn on the metric's charts), statistic
        (count, count_below, sum, min, max, mean, ratio, median, percentile, truncated_mean,
        mad, iqr — the mergeability table: only count/min/max/sum merge across time/series
        directly, mean/ratio need the counts too, the rest never merge). Relations between
        metrics (bounded_by, part_of, ...) go through catalog_relate.
        `basis` (required) is one line saying what you checked; confidence is at most 0.9
        (1.0 is reserved for the user). Writes are origin=claude: they never override a user
        claim or a higher-ranked origin, and the result says whether each claim is now the
        winner. Bad claims are rejected individually."""
        try:
            return _dump({"results": service.ws.catalog_write_claude(source, claims)})
        except ValueError as e:
            raise _fail(e) from e

    @mcp.tool()
    def catalog_propose(claims: list[dict[str, Any]], source: str = "default") -> str:
        """End-of-session (/telemetry-nerd:wrap): PROPOSE catalog updates for the user to
        approve in the UI, up to 50 per call. Each: {metric, field, value, confidence, basis,
        evidence?} with the fields and values of catalog_write; evidence: finding/panel ids
        (f3, p7) the value rests on. Nothing reaches the catalog until the user approves
        (then a claim origin=claude verified_by=user; an edited value is the user's own claim).
        Use catalog_write instead for what you need now, mid-investigation. Items are checked
        one by one: unknown metric, bad value, duplicate of an open proposal, already confirmed
        by the user. Returns {results: [{metric, field, status: proposed|rejected,
        proposal?, reason?}]}."""
        try:
            return _dump({"results": service.retro.catalog_propose(source, claims)})
        except ValueError as e:
            raise _fail(e) from e

    @mcp.tool()
    def lesson_propose(
        text: str,
        scope: dict[str, Any],
        evidence: list[str],
        expires: str | None = None,
    ) -> str:
        """PROPOSE a methodology lesson for later sessions (the user approves it in the UI).
        text: one actionable sentence ("for checkout, split latency by region before reading
        p95: one region carries the tail").
        scope (required): {source, service?, metric_family?, labels?} where it applies.
        evidence (required): the findings/panels (f3, p7) it comes from.
        The scope is NEVER broader than the evidence: at least one cited item must cover all
        of it (evidence about service_name="checkout" carries a checkout lesson, not a
        source-wide one; two services are not "the source"); refused with what each item
        covers (lesson_beyond_evidence). metric_family (a prefix or * glob) narrows it to one
        metric family; without it the lesson applies across the scope's metrics.
        expires: a duration (90d) or date (2027-03-01); default 180 days, at most 2 years.
        Returns {lesson, scope_check: {covered_by, partial}}."""
        try:
            lesson = service.retro.lesson_propose(
                text, LessonScope.model_validate(scope), evidence, expires
            )
            return _dump(
                {"lesson": lesson.id, "status": lesson.status,
                 "scope_check": lesson.scope_check.model_dump(),
                 "expires": iso(lesson.expires_at_ms)}
            )  # fmt: skip
        except (ValidationError, NotFound, ValueError) as e:
            raise _fail(e) from e

    @mcp.tool()
    def lesson_refute(lesson: str, evidence: list[str], reason: str) -> str:
        """Mark an approved lesson refuted: a finding (f…) whose scope overlaps the lesson's
        shows it no longer holds. reason: what the finding shows. The lesson then never
        surfaces again (the user sees why in the Proposals view)."""
        try:
            out = service.retro.refute_lesson(lesson, evidence, reason, "claude")
            return _dump({"lesson": out.id, "status": out.status})
        except (NotFound, ValueError) as e:
            raise _fail(e) from e

    @mcp.tool()
    def lessons_for(
        source: str,
        services: list[str] | None = None,
        metric_families: list[str] | None = None,
        labels: dict[str, str] | None = None,
    ) -> str:
        """Approved lessons from earlier sessions that apply here: scope source equal, and its
        service / metric_family / labels, when it names one, among those you pass. Call it once
        the source and the services in question are known (start, investigate). `held` counts
        approved lessons on this source scoped to other services or families (pass them to see
        those). A lesson is a prior from past evidence, not evidence: say it applies, cite its
        evidence ids, and still check it in the data."""
        return _dump(service.retro.lessons_for(source, services, metric_families, labels))

    @mcp.tool()
    def proposals_list(status: str | None = None) -> str:
        """Catalog proposals and lessons on file, newest first (status: proposed | approved |
        rejected | refuted | expired to filter). Check it before proposing so nothing is
        proposed twice."""
        out = service.retro.listing(status)
        brief = {
            "pending": out["pending"],
            "catalog": [
                {k: p[k] for k in ("id", "status", "metric", "field", "value")}
                for p in out["catalog"][:30]
            ],
            "lessons": [
                {
                    "id": x["id"],
                    "state": x["state"],
                    "text": x["text"][:120],
                    "scope": LessonScope.model_validate(x["scope"]).describe(),
                }
                for x in out["lessons"][:30]
            ],
        }
        return _dump(brief)

    @mcp.tool()
    async def catalog_scan(
        source: str = "default",
        metrics: list[str] | None = None,
        prefix: str | None = None,
        limit: int = 25,
        window: str = "30m",
        refresh: bool = False,
    ) -> str:
        """Measure what a short time range (`window`) of raw samples says about catalogued metrics: negatives,
        monotonic growth, counter resets, small decreases (a counter never does that). Writes
        origin=stats claims (type counter/gauge when the evidence is strong, bounds >=0 to fill a
        gap; never over a pack, Claude or user claim; typical_range = observed p1-p99 with
        min/max for non-counters, descriptive and shown as a "typical range" y view, never a
        bound) and files contradictions (a declared gauge
        that only grows, a counter that decreases, negative values) as system findings.
        Targets: `metrics`, else `prefix`, else the metrics this workspace already queried. Bounded:
        <= 100 queries per call, a time budget, metrics scanned in the last day skipped, metrics
        above the source's series cap skipped. A short time range only suggests: say so."""
        try:
            return _dump(
                await service.scan_metrics(source, metrics, prefix, limit, window, refresh)
            )
        except SourceError as e:
            raise _source_error(e) from e
        except ValueError as e:
            raise _fail(e) from e

    def _rel_dict(r: Any) -> dict:
        w = r.winner
        out: dict[str, Any] = {
            "subject": r.subject, "kind": r.kind, "object": r.object, "origin": w.origin,
            "confidence": w.confidence, "contested": r.contested,
        }  # fmt: skip
        if w.params:
            out["params"] = w.params
        if w.basis:
            out["basis"] = w.basis
        if w.retracted:
            out["retracted"] = True
        return out

    def _bind_dict(b: Any) -> dict:
        w = b.winner
        out: dict[str, Any] = {
            "kind": b.kind, "key": b.key, "roles": w.roles, "join_on": w.join_on,
            "origin": w.origin, "confidence": w.confidence, "contested": b.contested,
        }  # fmt: skip
        if w.basis:
            out["basis"] = w.basis
        if w.retracted:
            out["retracted"] = True
        return out

    @mcp.tool()
    def catalog_relate(
        claims: list[dict[str, Any]], level: str = "catalog", source: str = "default"
    ) -> str:
        """Record typed edges between metrics (level=catalog) or datasets (level=workspace), up to
        200 per call. Each claim: {subject, kind, object, confidence, basis, params?, retract?}.
        kinds: derived_from, part_of (errors part_of requests), same_quantity, upstream_of,
        bounded_by (subject never exceeds object at the same labels: avail bounded_by size),
        threshold_by (the object is a known threshold line for the subject: critical temperature,
        request; params tone bad|warn|info),
        bounded_by/threshold_by take params join_on (labels shared), matchers ({"resource": "memory"}),
        applies_to ("rate" bounds rate(subject)), zero_is_unlimited, expr (derived target such as
        "quota / period"), label,
        correlated (needs params {coefficient, lag_ms, scope}; evidence, capped at 0.7).
        `basis` is required; confidence at most 0.9. Set retract=true to say an edge does not hold
        (it removes a wrong pack edge without erasing history). Origin is always claude: user
        claims outrank you, and the result says whether each claim is now the winner."""
        try:
            return _dump({"results": service.ws.relate_claude(source, claims, level)})  # type: ignore[arg-type]
        except ValueError as e:
            raise _fail(e) from e

    @mcp.tool()
    def catalog_bind(
        kind: str,
        key: str,
        roles: dict[str, str | None],
        confidence: float,
        basis: str,
        join_on: list[str] | None = None,
        retract: bool = False,
        level: str = "catalog",
        source: str = "default",
    ) -> str:
        """Bind signals to the roles of a model for one service/resource `key`. kinds and roles:
        littles_law {arrival_rate, latency, concurrency}; RED {rate, errors, duration};
        USE {utilization, saturation, errors}. Give every role: a metric name, or null when no
        such signal exists: each null raises a Gap recommending the missing instrumentation.
        `join_on` lists the labels that tie the signals together. Same basis/confidence rules as
        catalog_relate; origin is claude."""
        try:
            return _dump(
                service.ws.bind_claude(
                    source,
                    kind,
                    key,
                    roles,
                    join_on=join_on,
                    confidence=confidence,
                    basis=basis,
                    retract=retract,
                    level=level,  # type: ignore[arg-type]
                )
            )
        except (NotFound, ValueError) as e:
            raise _fail(e) from e

    @mcp.tool()
    async def entities(
        kind: str = "service",
        label: str | None = None,
        metric: str | None = None,
        window: str = "1h",
        recent: str = "5m",
        end: str = "now",
        limit: int = 50,
        source: str = "default",
    ) -> str:
        """Which services exist? (or instances, namespaces, nodes): the values of the
        identifying labels (kind=service: service_name, service, app, k8s_deployment_name, job,
        ...; instance: service_instance_id, instance, pod, host; namespace; node) in series with
        samples in the `window` (a time range) before `end`, from the source's label index (cheap: no samples
        read; cached a minute). Per entity: the metric families and metrics it reports,
        `active_recent` (samples in the last `recent`), and the binding_suggest ids whose metrics
        it reports (`next`: binding_suggest(kind="RED", key=<entity>)). `metric` narrows to the
        entities one metric reports; `label` searches one label of your choosing. `coverage`
        says which labels were searched and which are absent: run this before saying a service
        does not exist, and cite it; an entity not listed is "not found under these labels in
        this time range", never "absent"."""
        try:
            return _dump(
                await service.entity_index.entities(
                    source, kind, label, metric, window, recent, end, limit
                )
            )
        except SourceError as e:
            raise _source_error(e) from e
        except ValueError as e:
            raise _fail(e) from e

    @mcp.tool()
    def binding_suggest(
        kind: str | None = None,
        key: str | None = None,
        limit: int = 10,
        source: str = "default",
    ) -> str:
        """Propose model bindings from what the catalog already knows (metric names, types, packs,
        relations; nothing is queried from the source). kind: littles_law | RED | USE (default all).
        key: a suggested scope key (http.server, node:cpu, k8s:container-cpu, ...) to narrow, or
        the service/instance name to bind for (it is then used as the binding key). Returns
        ranked suggestions: id, kind, key, roles {role: metric|null}, per-role `detail` (confidence,
        basis [pack|naming|relation], form, expr hint: rate() for counters, histogram _sum/_count
        and _bucket for latency, never a precomputed percentile while a histogram exists, plus
        `alternatives` and `ambiguous`), `unfilled` roles with `suggest_instrumentation` (name,
        type, why, and `where`: the entity/scope, plus a citation near a sibling metric's known
        code location when catalog_context has found one), and join_on label hints (conventions:
        verify against the series). Check the picks, then confirm with `binding_accept(id, basis)`
        or `catalog_bind`."""
        try:
            return _dump(service.ws.binding_suggest(source, kind, key, limit))
        except ValueError as e:
            raise _fail(e) from e

    @mcp.tool()
    def binding_accept(
        id: str,
        basis: str,
        key: str | None = None,
        overrides: dict[str, str | None] | None = None,
        join_on: list[str] | None = None,
        confidence: float | None = None,
        source: str = "default",
    ) -> str:
        """Confirm a `binding_suggest` suggestion by id: a catalog_bind with its roles and
        join_on. `basis` (required) says what you checked. `key` names the entity to bind (as in
        binding_suggest); `overrides` {role: metric|null} swaps a role for one of its listed
        alternatives; confidence defaults to the suggestion's (at most 0.9). Unfilled roles raise
        Gaps exactly as in catalog_bind."""
        try:
            return _dump(
                service.ws.binding_accept(
                    source, id, basis=basis, key=key, overrides=overrides,
                    join_on=join_on, confidence=confidence,
                )
            )  # fmt: skip
        except (NotFound, ValueError) as e:
            raise _fail(e) from e

    @mcp.tool()
    async def show_binding(
        source: str = "default",
        kind: str | None = None,
        key: str | None = None,
        suggestion: str | None = None,
        range: str | None = None,
        start: str = "now-1h",
        end: str = "now",
        step: str = "auto",
        matchers: dict[str, str] | None = None,
        error_matcher: str | None = None,
    ) -> str:
        """Draw a USE / RED / Little's law metric set as ONE panel group: one time range and step,
        linked crosshair and selection, a header naming the binding. Pass `kind` + `key` of a
        confirmed binding (catalog_bind / binding_accept), or `suggestion` (a binding_suggest id,
        e.g. RED:otel_http) to look before confirming. range: a duration back from now ("6h"),
        else start/end. matchers {label: value} narrow every role (e.g. {"service_name": "cart"}).
        Each role is drawn in the form its semantics call for: rates of counters; RED errors as
        errors / requests with a Wilson 95% band (a separate error counter over the requests, or
        the request metric split by the status matcher of the suggestion's expr hint; when no
        status label is known pass error_matcher, e.g. 'status_code=~"5.."'); latency from a
        histogram as its distribution (heatmap / percentile bands, never averaged percentiles);
        utilization on its natural 0..1 axis; saturation with its bounded_by limit line;
        concurrency as the gauge. Roles with more than 5 members are drawn as fleets; a missing
        role is a gap card naming the instrumentation that would fill it. Label names in hints
        are conventions: check `notes` and role errors. Returns {group, kind, key, range, step,
        roles {role: {panel, metric, form, view, members, notes} | {gap, suggest} | {error}},
        gaps}. Little's-law consistency is check_littles_law's job, not this view's."""
        try:
            if range is not None:
                start, end = f"now-{range.strip()}", "now"
            g = await service.show_binding(
                source=source, kind=kind, key=key, suggestion=suggestion, start=start, end=end,
                step=step, matchers=matchers, error_matcher=error_matcher, actor="claude",
            )  # fmt: skip
        except SourceError as e:
            raise _source_error(e) from e
        except (NotFound, ValueError) as e:
            raise _fail(e) from e
        return _dump(group_summary(g, ui_url))

    @mcp.tool()
    async def binding_verdict(
        source: str = "default",
        kind: str | None = None,
        key: str | None = None,
        group: str | None = None,
        suggestion: str | None = None,
        range: str | None = None,
        start: str = "now-1h",
        end: str = "now",
        step: str = "auto",
        reference: str = "auto",
        tz: str = "UTC",
        matchers: dict[str, str] | None = None,
        error_matcher: str | None = None,
        alpha: float = 0.05,
    ) -> str:
        """Per-signal verdicts for a USE / RED / Little's law binding: did each role move
        against reference time ranges, how, when, and which golden signal moved first. Pass a panel
        group id (`group`, from show_binding: its time range, step and matchers are used and its
        roles get verdict badges), or kind + key of a confirmed binding, or a binding_suggest
        `suggestion`. reference: previous (4 preceding time ranges) | day (7 previous days) | week
        (4 previous weeks) | profile (the cached operating profile's seasonality picks day or
        week) | auto (profile if cached, else previous). Per role: errors = the error share on
        effective n (Wilson / binomial); latency = the share of requests above the reference's
        ~p95 bucket edge (from histograms; never averaged percentiles); rates, concurrency,
        utilization, saturation = the per-step value; utilization near its bound is reported as
        at_capacity. Two detectors per role (level over the time range vs the reference spread; CUSUM
        episodes for onsets), Bonferroni over roles at family-wise `alpha`. Returns {reference,
        family, roles {role: {status changed|no_change|insufficient|gap|error, direction,
        pattern level|shift|blip|burst|sustained, onset {at, interval}, level, episodes,
        evidence, source, ...}}, summary {moved, first, order, text}, variation}. Sources: a
        changed role = special cause (undetermined when its data has measurement-system
        issues), no change = common cause; the Little's law model_check carries its own.
        Ordering is claimed only when onset intervals do not overlap ("simultaneous" otherwise)."""
        try:
            if range is not None:
                start, end = f"now-{range.strip()}", "now"
            out = await service.binding_verdict(
                source=source, kind=kind, key=key, group=group, suggestion=suggestion,
                start=start, end=end, step=step, reference=reference, tz=tz, matchers=matchers,
                error_matcher=error_matcher, alpha=alpha, actor="claude",
            )  # fmt: skip
        except SourceError as e:
            raise _source_error(e) from e
        except (NotFound, ValueError) as e:
            raise _fail(e) from e
        return _dump(with_cite(out))

    @mcp.tool()
    def catalog_relations(
        source: str = "default",
        metric: str | None = None,
        kind: str | None = None,
        level: str = "catalog",
        include_retracted: bool = False,
    ) -> str:
        """Resolved relations and bindings, optionally only those touching `metric` or of one
        `kind`. `contested` means a lower-ranked claim disagrees with the winner."""
        try:
            out = service.ws.catalog_relations(source, metric, kind, level, include_retracted)  # type: ignore[arg-type]
        except ValueError as e:
            raise _fail(e) from e
        return _dump(
            {
                "relations": [_rel_dict(r) for r in out["relations"]],
                "bindings": [_bind_dict(b) for b in out["bindings"]],
            }
        )

    @mcp.tool()
    async def operating_profile(expr: str, source: str = "default", refresh: bool = False) -> str:
        """What `expr` normally looks like: 1h buckets over 30 days (T1 operating profile).
        Computed on first use (panels you show are profiled in the background), cached, refreshed
        daily; refresh=true recomputes now. Counters are profiled as rates; rate query windows widen to
        the 1h step; quantile expressions are profiled as per-hour quantiles (never averaged).
        Returns kind, coverage, robust range over hourly values (p0.5..p99.5, median, MAD),
        envelope (robust tails of intra-hour min/max), absolute min/max, and per series the
        seasonal model chosen by leave-one-out error (none | hour_of_day | hour_of_week, counted in the source's timezone: UTC unless source_connect set one)
        with its amplitude and band width. Read the caveats: short_history, gaps,
        low_n_tails, looks_like_counter, quantile_series."""
        try:
            return _dump(await service.operating_profile(expr, source, refresh))
        except SourceError as e:
            raise _source_error(e) from e

    @mcp.tool()
    async def show(
        dataset: str,
        question: str,
        unit: str | None = None,
        mark: str = "auto",
        windows: list[dict] | None = None,
        quantiles: list[float] | None = None,
        view: str | None = None,
        segment: str | None = None,
        overlap: float | None = None,
        raw: bool = False,
        bounds_lo: float | None = None,
        bounds_hi: float | None = None,
        metric_type: MetricType | None = None,
        target: ChartTarget = None,
        compute: list[str] | None = None,
    ) -> str:
        """Draw a dataset as a panel (mean line + min/max envelope) in the shared workspace.

        target="charts": the user only wants to see something ("graph p99 of checkout"), not
        investigate it. The panel goes to the Charts page (panels only; created on first use)
        and the active workspace stays as it is. Omit it to draw in the active workspace.

        question is REQUIRED: the explicit question this graph answers, e.g.
        "Did checkout latency rise after the 14:00 deploy?".
        unit: optional y-axis unit (e.g. "s", "B", "ms", "items", "req/s"). Pass it
        when you know the unit from context the metric name doesn't reveal — you read
        the emitting code, or you know the generating tool's conventions. Your unit
        overrides suffix inference and is persisted with provenance ("provided by
        claude"), so only pass a unit you can actually vouch for. It is CHECKED: a unit that
        contradicts what the catalog or a derivation rule says the expression returns is
        refused (a label never rescales data). Named failure mode — ratio vs percent: a
        fraction of a whole (1 - rate(idle), errors/total, s/s) is unit "ratio" in [0,1];
        "%" means 0-100 and needs 100 * (...) in the expression. Same for s vs ms and bytes
        vs bits. If the catalog is wrong, fix it with catalog_write (basis) instead.
        bounds_lo / bounds_hi: optional natural bounds of what the expression measures, for a
        derived expression the catalog cannot bound (a ratio of your own making, an
        error rate, a utilisation). Like unit, they are recorded as "asserted by claude" and
        shown in the badge, so only assert what physically holds (e.g. 0 and 1 for a fraction
        of a whole). They OVERRIDE the catalog's and any derived bounds for this panel. Not
        stored (a warning says so) on heatmap, histogram, spc, spectrum or filter panels. Closed bounds become the default y axis (zoom stays available, badged).
        metric_type: optional type of what the expression measures (counter, gauge, histogram,
        summary...), recorded as "asserted by claude" like unit. Pass it when the catalog does
        not know the type: a line whose type nothing determines is drawn under the cautious
        model (never merged across time, labelled "type undetermined").
        Known derivations (1 - rate(idle), errors/total, used/limit, 100 * ratio) are bounded
        automatically; pass these only when no rule applies or the rule is wrong.
        mark: auto (heatmap for distributions, lines otherwise). For distributions also:
        percentiles (per step, the SOURCE bucket holding each of `quantiles`, 1-4 of 0.5, 0.9,
        0.95, 0.99, 0.999, drawn only where n >= 10/(1-q); never interpolated), histogram,
        ecdf, quantile_curve (inverse ECDF as bucket boxes), ccdf (P(X > x), log-log, exact at
        bucket edges), qq (quantiles of windows[0] against windows[1], y=x = same distribution;
        needs exactly 2 windows, e.g. before vs after a deploy). The last five need windows and
        are the OPENING view of one distribution panel whose toggles switch between them: draw one
        panel per question and tell the user which toggle answers an adjacent one (CCDF: the
        tail). show with another of these marks on a dataset and time ranges an open panel
        already draws switches that panel's view instead (answer reused: true, same panel id) and
        records the question as that view's title.
        spc (time series): control chart from analyze: series, centre line, 3-sigma band,
        violations, shaded baseline; windows=[{start, end}] is the baseline (default first half).
        seasonal (time series, after compare_seasonal): now vs previous cycles (faint), their
        median and 90% band, flagged points; the user can switch to the ratio view.
        fleet (many series of one metric, after fleet or directly): spread band across members
        (min-max, 10-90, 25-75 shaded), median, outlying members drawn and labelled, n per step.
        littles (the concurrency dataset of check_littles_law): per group, L and λ·W per window
        with 95% bands and a ratio strip (1 = consistent) coloured by verdict.
        spectrum / spectrogram (time series): periodicity panels; spectrogram needs `segment`
        (e.g. "30m", state it in your answer) and takes `overlap` (default 0.5). view: for a panel
        drawn from filter(): the default view (overlay | filtered | removed | raw).
        windows (histogram/ecdf/qq): 1-4 [{start, end, label}] compared on one chart, e.g. the
        spike vs the preceding baseline; each time range sums whole query steps, n is shown per
        time range.
        More series than a line chart draws (5) are never dropped: members of one group (pods,
        instances... of one metric) are drawn as a fleet (mark auto); other series as the 4 that
        stand out most plus one grey "others" band (their median and min-max). `warnings` says
        which, and names every summarised series. Percentiles over the budget are refused.
        A plain selector of a counter (a running total) is drawn as its rate, from a new dataset
        over the same time range; the answer says so under `auto`. raw=true draws exactly the dataset.
        Code outputs (expr code:<node>/<name>) are fixed data: drawn as produced, unit as the code
        declared it, a declared interval as the band; ops that re-fetch (compare_seasonal,
        reference time ranges, marginals, profiles) refuse them. A fit (estimate) is not drawn: show
        its _prediction dataset or cite its parameters as statistics.
        compute: opt the panel in to compute features (model output, off by default). Only
        ["normal"] here: the seasonal normal band from the operating profile (computed on first
        use), whose range then joins the default y range. Without it the panel is the plain
        chart: series, envelope, n and missing, limit line. Other compute features are their own
        call, and making it is the opt-in: show_marginal, filter, an analysis mark (spc, fleet,
        seasonal, littles, spectrum, spectrogram). With no compute server attached any opt-in
        fails with compute_unavailable; drop it to draw the plain chart.
        Returns {panel, url, warnings, reused?, auto?, y_range_notes?} (url: the panel on the Charts page
        for target="charts"): the y range defaults to the reference
        range (data, normal range when opted in, physical limit); y_range_notes says what was
        not available.
        """
        with _target_scope(target):
            try:
                wins = [
                    Window(
                        start_ms=parse_time(str(w["start"]), service.clock()),
                        end_ms=parse_time(str(w["end"]), service.clock()),
                        label=str(w.get("label", "")),
                    )
                    for w in windows or []
                ]
                res = await service.show_auto(
                    dataset,
                    question,
                    raw=raw,
                    unit=unit,
                    mark=mark,
                    windows=wins,
                    quantiles=quantiles,
                    view=view,
                    segment=segment,
                    overlap=overlap,
                    bounds_lo=bounds_lo,
                    bounds_hi=bounds_hi,
                    metric_type=metric_type,
                    compute=compute,
                )
            except ChartRejected as e:
                raise ToolError(f"chart rejected: {e}") from e
            except (NotFound, ValueError) as e:
                raise ToolError(str(e)) from e
            ctx = await service.y_context(
                res.panel.id, "claude"
            )  # catalog bounds, limit, normal range
            out: dict[str, Any] = {
                "panel": res.panel.id,
                "url": _panel_url(res.panel.id, target),
                "warnings": [i.message for i in res.issues],
            }
            if res.reused:
                out["reused"] = True
            if res.panel.spec.get("auto"):
                a = res.panel.spec["auto"]
                out["auto"] = {
                    "transform": a["transform"],
                    "from": a["source_dataset"],
                    "reason": a["reason"],
                }
                out["drawn_dataset"] = res.panel.dataset_ids[0]
            if ctx is not None and ctx.notes:
                out["y_range_notes"] = ctx.notes
            if (
                ctx is not None and ctx.reframes
            ):  # proposals: accept one with `reframe`, never silent
                out["reframings"] = [
                    {"index": i, "title": r.title, "reason": r.reason, "basis": r.basis}
                    for i, r in enumerate(ctx.reframes)
                ]
            if ctx is not None and ctx.lines:
                out["context"] = [
                    {
                        "kind": ln.kind,
                        "line": ln.label or ln.metric,
                        "origin": ln.origin,
                        "basis": ln.basis,
                    }
                    for ln in ctx.lines
                ]
            if hint := service.seasonal_suggestion(dataset, mark):
                out["suggest"] = hint
            return _dump(out)

    @mcp.tool()
    def plot_data(
        question: str,
        series: list[dict[str, Any]] | None = None,
        unit: str | None = None,
        kind: str = "line",
        data: dict[str, list[Any]] | list[Any] | None = None,
        columns: list[str] | None = None,
        labels: list[str] | None = None,
        compute: str | None = None,
        set: list[dict[str, Any]] | None = None,
        bounds: list[float | None] | None = None,
        cumulative: bool = False,
        metric_type: MetricType | None = None,
        bounds_lo: float | None = None,
        bounds_hi: float | None = None,
        target: ChartTarget = None,
        scale: Literal["linear", "ratio"] = "linear",
        intervals: dict[str, list[list[float] | None]] | None = None,
        table: dict[str, Any] | None = None,
    ) -> str:
        """Draw data YOU supply as a line panel in the shared workspace: no source query.

        For showing the user numbers you hold (a computation, a table from the conversation, a
        comparison), not for investigating a source: use query + show for that. The data is
        fixed, never re-fetched, and labelled as supplied by you.

        question is REQUIRED: what this graph answers.
        series: [{label, ts: [...], values: [...]}]; one entry per line. ts are epoch
        milliseconds or ISO-8601 with timezone, strictly increasing, whole seconds; values are
        finite numbers, same length as ts. Points missing from a series show as gaps.
        data: instead of series, one shared table. Labelled columns {"ts": [...], "a": [...]}
        (the column named ts, time or timestamp is the time axis) or a matrix [[ts, a, b], ...]
        (the first column is the time axis; columns names them, default c0, c1, ...). Time is
        epoch milliseconds or ISO-8601 with timezone; every other column is one line; null is a gap.
        At most 5 lines per plot: for 6..8 series call once per group of at most 5 (small
        multiples, same y-range); more than 8 is over_limit.
        kind: "line", "heatmap", "histogram_heatmap", "histogram", "ecdf", "qq", "quantile_curve", "ccdf", "bar" or
        "bar_grouped". Circular and 3-D forms are never
        rendered, with no override: such a kind fails with refused_form and nothing is drawn. For parts of a
        whole, call again with kind="bar".
        kind="heatmap": data is a matrix [[...], ...] or labelled columns, up to 100 rows by
        100 columns, no time axis; labels name the rows (default r0, r1, ...), columns the
        matrix columns (default c0, c1, ...). The legend states the colour mapping.
        kind="histogram_heatmap": a series of histograms over time (Prometheus buckets or an
        Elasticsearch histogram aggregation). data is a matrix [[ts, b0, b1, ...], ...], time in epoch
        milliseconds then one count per bucket; bounds are the buckets' upper edges in column order
        (REQUIRED, null = +Inf). Time is x, your own buckets are y (never rebinned), colour is the
        count per interval. cumulative=true says the counts are Prometheus classic _bucket counters
        (cumulative over le and over time): they are differenced and a counter reset is a blank
        cell, not a negative count; the first snapshot only anchors the first interval.
        kind="histogram"|"ecdf"|"qq"|"quantile_curve"|"ccdf": data is an array [...], labelled columns or a matrix,
        no time axis, at most 4 columns (more is over_limit). qq takes exactly 2 columns (else
        kind_shape_mismatch), of any lengths, plots their quantiles against each other and states
        each n; null values are dropped and counted.
        kind="bar": data is an array or one labelled column; labels (REQUIRED, one per bar, at most
        50 bars) name the bars. Sorted descending, zero baseline; null is drawn as "no value".
        kind="bar_grouped": data is 2 to 4 labelled columns sharing labels; one bar series each.
        Both bar kinds draw a value axis with ticks and the unit, and a value on each bar up to 12
        categories (grouped: whatever the number of series).
        scale (bar kinds only): "linear" (default) for amounts, from a zero baseline. "ratio" when
        the values ARE ratios (a / b, now / baseline, 2024 count / 2021 count: 1 means no change):
        you declare it, nothing guesses it. Ratios are drawn on a log axis centred on 1 with
        symmetric ends (x0.5 ... x2), bars growing up or down from a marked no-change line at 1,
        values labelled as x-multiples; every value must be > 0 (else not_positive). Never draw
        ratios or % change as linear bars from zero: the eye then reads 0.5 and 2 as unequal changes.
        For % change, pass the ratio (1 + pct/100) with scale="ratio". Linear bars that look like
        ratios (unit "a / b", ratio, x, vs, index; question naming a ratio or a change; no unit and
        every value in (0, 10) on both sides of 1) are drawn but warn ratio_on_zero_baseline,
        also a caveat on the panel: draw again with scale="ratio" if they are ratios.
        intervals (bar kinds only): {column: [[lo, hi] | null, ...]}, one entry per row (the column
        of an array is "values"), drawn as a whisker on each bar, e.g. a confidence interval;
        lo <= value <= hi (else bad_interval), null where there is none or the value is null.
        unit: optional y-axis unit, recorded as "provided by claude".
        metric_type, bounds_lo, bounds_hi: optional type of what the numbers measure (counter,
        gauge, histogram, summary...) and natural bounds, recorded as "asserted by claude" like
        unit. Line panels only (kind="line", series or data): any other kind refuses them.
        Without metric_type the line's type is undetermined and it is drawn under the cautious
        model: never merged across time (it may be a percentile), so every point stays at its own
        step; a note says so, and when every series only rises another says "type unknown, may
        need rate()". Without unit the axis reads "unit unknown"; without bounds no natural range
        is drawn. Pass what you know.
        set: a metric set instead of series/data: [{name, role?, series | data, unit?}], 1 to 6
        members that you read together (e.g. request rate, error rate, p99 of one service), with
        the one question for the set. Each member's series or data takes the forms above and is
        drawn as its own panel with its own y scale and unit, all on one shared time axis, window
        and crosshair, in one workspace entry. Members are never resampled onto each other: each
        states its n, missing, step and coverage. A set draws; it does not say the members are
        related, that claim is yours. More than 6 members is over_limit: split into two sets.
        Returns {group, url, roles, notes} instead of {panel, url, warnings}.
        compute: opt in to a compute-server feature by name. No compute server exists yet, so
        any value fails with compute_unavailable; leave it out to draw the plain chart.
        target="charts": draw on the Charts page instead of the active workspace (see show);
        the right place for "show me a graph of X" that is not an investigation.
        table: instead of data, draw columns of a table dataset (table_import, tn.put_table):
        {"dataset": "d7", "columns": ["share"], "labels": "road_type"}. Every kind but line and
        histogram_heatmap; labels names the column whose values name the bars (bar kinds), and
        intervals come from the table's declared intervals. The panel illustrates the table, it
        is not evidence: cite the table's cells as statistics. The limits above apply (filter or
        aggregate in run_code first).
        Returns {panel, url, warnings}; a line panel adds series: ["label: n=.., missing=.."], where
        missing counts the steps of the panel's grid (the coarsest step holding every stamp you
        gave) where that line has no value from you (a null, or a stamp only other lines have).
        Those steps, and only those, are marked "no value supplied" on the panel's coverage rug:
        your data has no source, so nothing else about its coverage is inferred.
        """
        if set is not None:
            if series is not None or data is not None:
                raise ToolError("pass set alone: each member carries its own series or data")
            with _target_scope(target):
                try:
                    check_compute_opt_in(compute)
                    group = service.plot_metric_set(question, set)
                except (ChartRejected, ValueError) as e:
                    raise ToolError(str(e)) from e
                return _dump(group_summary(group, ui_url))
        drawn_from = None
        if table is not None:
            if (
                series is not None
                or data is not None
                or labels is not None
                or intervals is not None
            ):
                raise ToolError("pass table alone: data, labels and intervals come from it")
            if kind in ("line", "histogram_heatmap"):
                raise ToolError(
                    f"kind={kind} is not drawn from a table: put the series with tn.put in "
                    "run_code and show it"
                )
            # `set` is a parameter here
            unknown = sorted(k for k in table if k not in ("dataset", "columns", "labels"))
            if unknown or not isinstance(table.get("dataset"), str):
                raise ToolError("table is {dataset, columns: [..], labels?: column}")
            try:
                data, labels, intervals = plot_table_columns(
                    service.datasets, table["dataset"], list(table.get("columns") or []),
                    table.get("labels"),
                )  # fmt: skip
            except (NotFound, ValueError) as e:
                raise _fail(e) from e
            if kind not in BAR_KINDS:
                intervals = None
            drawn_from = table["dataset"]
        if (series is None) == (data is None):
            raise ToolError("pass exactly one of series or data")
        if (
            kind in ("heatmap", "histogram_heatmap")
            or kind in SAMPLE_PLOT_KINDS
            or kind in BAR_KINDS
        ) and data is None:
            raise ToolError(f"kind={kind} takes data (a matrix or columns), not series")
        if kind not in BAR_KINDS and (scale != "linear" or intervals is not None):
            raise ToolError(f"scale and intervals apply to bar kinds only, not kind={kind}")
        asserted = AssertedFacts(metric_type, bounds_lo, bounds_hi)
        if asserted != NOTHING_ASSERTED and kind != "line":
            raise ToolError(
                f"metric_type and bounds apply to kind=line only, not kind={kind}: leave them out"
            )
        with _target_scope(target):
            try:
                check_compute_opt_in(compute)
                if kind == "heatmap":
                    res = service.plot_heatmap(
                        question, data, columns, labels, unit=unit, drawn_from=drawn_from
                    )
                elif kind == "histogram_heatmap":
                    if bounds is None or not isinstance(data, list):
                        raise ToolError("histogram_heatmap needs bounds and data as a matrix")
                    res = service.plot_bucket_heatmap(question, data, bounds, cumulative, unit=unit)
                elif kind in BAR_KINDS:
                    res = service.plot_bars(
                        question, data, kind, labels, unit=unit, scale=scale, intervals=intervals,
                        drawn_from=drawn_from,
                    )  # fmt: skip
                elif kind in SAMPLE_PLOT_KINDS:
                    res = service.plot_cumulative(
                        question, data, kind, columns, unit=unit, drawn_from=drawn_from
                    )
                elif data is not None:
                    res = service.plot_table(
                        question, data, columns, unit=unit, kind=kind, asserted=asserted
                    )
                else:
                    res = service.plot_inline(
                        question, series or [], unit=unit, kind=kind, asserted=asserted
                    )
            except (ChartRejected, ValueError) as e:
                raise ToolError(str(e)) from e
            out = {
                "panel": res.panel.id,
                "url": _panel_url(res.panel.id, target),
                "warnings": [i.message for i in res.issues],
            }
            if kind == "line":
                out["series"] = service.stated_coverage(res.panel)
            return _dump(out)

    @mcp.tool()
    def table_import(
        name: str,
        path: str | None = None,
        csv: str | None = None,
        time_column: str | None = None,
        delimiter: str | None = None,
        description: str | None = None,
    ) -> str:
        """Import an external table (a CSV or parquet file, or CSV text) into the datastore as a
        table dataset, for data that is not a telemetry source (e.g. a records export): run_code
        reads it, its results can be cited. Imported data is evidence about itself, never about a
        telemetry source: a finding citing it (or anything computed with it, telemetry inputs or
        not) has scope.source="table" and scope.selector the table name (the result's `scope`).

        name: lowercase letters, digits and _ (the table's name in run_code: tn.table(name)).
        path: an absolute path on the daemon's machine to ONE .csv, .tsv, .parquet or .pq file
        (format from the file's name; links are resolved, then only that regular file is read).
        csv: CSV text instead of a path (at most 5 MiB). Exactly one of path or csv.
        time_column: the column holding each record's time (timestamp, date, epoch ms or
        ISO-8601 text with timezone): its range becomes the table's time range. Optional.
        delimiter: CSV only, "," (default; ".tsv" files: tab), ";" or "tab".
        description: what the table is and where it came from, kept with its provenance.
        Limits: file 256 MiB, 5 000 000 rows, 500 columns, 1 GiB decoded; over a limit the import
        is refused (over_limit), never truncated. Refusals open with their code: bad_name,
        bad_path, not_found, unreadable, unsupported_format, over_limit, bad_table,
        bad_time_column. Importing the same name and content again returns the stored dataset.

        Then: run_code(code, inputs=["<dataset>"]) with tn.table("<name>") (polars); store
        results with tn.put_table (counts per group, ratios with intervals) or tn.put (a series
        over time_column); draw columns with plot_data(table={...}); cite a cell as
        {kind: statistic, dataset, name: <column>, value, interval | exact | uncertainty_unknown,
        method, params: {row: {<key column>: <value>}}}, as stored.
        Returns {dataset, name, rows, columns ["name: type"], origin {path, resolved, sha256,
        bytes, format, mtime}, time_range?, caveats?, cite, scope, reused?, same_name?}."""
        try:
            return _dump(
                service.import_table(
                    name, path=path, csv=csv, time_column=time_column, delimiter=delimiter,
                    description=description,
                )
            )  # fmt: skip
        except ValueError as e:
            raise _fail(e) from e

    @mcp.tool()
    def plot_csv(
        question: str,
        csv: str,
        unit: str | None = None,
        kind: str = "line",
        metric_type: MetricType | None = None,
        bounds_lo: float | None = None,
        bounds_hi: float | None = None,
        compute: str | None = None,
        target: ChartTarget = None,
    ) -> str:
        """Draw CSV text YOU supply as a line panel in the shared workspace: no source query.

        Same purpose as plot_data, for a table you hold as text. There is no file or URL input:
        pass the CSV itself.

        question is REQUIRED: what this graph answers.
        csv: first row is the header; the delimiter is a comma (';' and tab are refused). A
        column named ts, time or timestamp is the time axis (epoch milliseconds or ISO-8601
        with timezone, strictly increasing); every other column is one line of finite numbers.
        An empty cell is a missing value and shows as a gap. At most 5 MiB, 8 lines.
        kind: "line" (the only form drawn so far). Circular and 3-D forms are never rendered, with
        no override: such a kind fails with refused_form and nothing is drawn. For parts of a
        whole, call again with kind="bar".
        unit: optional y-axis unit, recorded as "provided by claude".
        metric_type, bounds_lo, bounds_hi: optional type of what the numbers measure (counter,
        gauge, histogram, summary...) and natural bounds, recorded as "asserted by claude".
        compute: opt in to a compute-server feature by name. No compute server exists yet, so
        any value fails with compute_unavailable; leave it out to draw the plain chart.
        target="charts": draw on the Charts page instead of the active workspace (see show).
        Returns {panel, url, warnings, series}: series states "label: n=.., missing=.." per line,
        missing being steps with no value (empty cells), which the coverage rug marks.
        """
        with _target_scope(target):
            try:
                check_compute_opt_in(compute)
                res = service.plot_csv(
                    question,
                    csv,
                    unit=unit,
                    kind=kind,
                    asserted=AssertedFacts(metric_type, bounds_lo, bounds_hi),
                )
            except (ChartRejected, ValueError) as e:
                raise ToolError(str(e)) from e
            return _dump({
                "panel": res.panel.id,
                "url": _panel_url(res.panel.id, target),
                "warnings": [i.message for i in res.issues],
                "series": service.stated_coverage(res.panel),
            })  # fmt: skip

    @mcp.tool()
    async def split_outcome(dataset: str) -> str:
        """Latency by outcome: for a histogram-backed dataset (latency distribution or
        histogram_quantile series) open TWO new panels, successful and failed requests, so fast errors
        cannot flatter the latency and slow errors cannot hide in it. The outcome label (status,
        code, outcome, result, ...) and its values are found and classified deterministically: HTTP
        2xx/3xx success, 5xx failure; 4xx and unknown values are left out and listed in `excluded`.
        Use it whenever you report latency for a service that returns errors, and say which label
        and values were used. Returns {label, success: {panel, dataset, values}, failure, excluded}."""
        try:
            return _dump(await service.split_outcome(dataset, "claude"))
        except (ValidationError, NotFound, ValueError, SourceError) as e:
            raise _fail(e) from e

    @mcp.tool()
    async def reframe(panel: str, index: int) -> str:
        """Show a metric in a form that carries its own context: accept reframing `index` from a
        panel's `show` answer (`reframings`), e.g. available instead of free memory, or used as a % of
        its limit. Creates a NEW panel over the same time range marked "reframed from <panel>"; the original
        stays. Propose reframings to the user in your reply; call this when it helps the question."""
        try:
            res = await service.reframe(panel, index, "claude")
        except (NotFound, ValueError, SourceError) as e:
            raise ToolError(str(e)) from e
        return _dump(
            {
                "panel": res.panel.id,
                "url": f"{ui_url}/#/panel/{res.panel.id}",
                "reframed_from": panel,
                "warnings": [i.message for i in res.issues],
            }
        )

    ws = service.ws

    def _t(text: str | None) -> int | None:
        return None if text is None else parse_time(str(text), service.clock())

    @mcp.tool()
    async def suggest_y_view(
        panel: str,
        mode: str,
        label: str,
        reason: str,
        lo: float | None = None,
        hi: float | None = None,
        replace: bool = False,
        baseline: str | None = None,
    ) -> str:
        """Offer the user another y-axis view of a time-series or fleet panel; the USER picks.
        (A fleet panel takes zero, data, reference, natural-bounds and band; not log, indexed or meaningful.)

        mode: zero (include 0), data (fit the data), meaningful (percentile panels: range
        only over buckets with n >= n_min, so a faded low-n outlier does not squash the
        real values), band (lo..hi), typical (the metric's observed p1-p99 from catalog_scan:
        descriptive, spikes beyond it are counted, never hidden), log (all values must be > 0; good when data spans
        more than 2 decades), indexed (needs baseline: window = each series' own mean over the time range,
        previous/week = the same series point by point; log axis, 1 centred; THE way to compare
        series of different scales, never a dual axis). label: short button text (<=40 chars). reason: ONE line
        shown to the user, e.g. "one n=13 bucket at 34 s squashes the 0.4-1.3 s p95".
        At most 4 per panel; same label replaces; replace=true clears the others.
        Never a second y-axis: for p50 vs p99 on separate scales, show two panels.
        Returns {panel, view, warnings}. The user's choice arrives as ambient
        panel.y_view_selected."""
        try:
            v = YView(
                mode=mode,
                label=label,
                reason=reason or None,
                lo=lo,
                hi=hi,  # type: ignore[arg-type]
                baseline=baseline,
                author="claude",  # type: ignore[arg-type]
            )
            ref = (
                await service.ensure_reference(panel, baseline, "claude")
                if mode == "indexed" and baseline in ("previous", "week")
                else None
            )
            saved, warnings = ws.suggest_y_view(panel, v, "claude", replace=replace, reference=ref)
            return _dump({"panel": panel, "view": saved.id, "warnings": warnings})
        except (ValidationError, NotFound, ValueError) as e:
            raise _fail(e) from e

    @mcp.tool()
    async def set_overlays(
        panel: str, normal: bool | None = None, limit: bool | None = None, ghost: bool | None = None
    ) -> str:
        """Switch reference layers on a time-series panel; only the flags you pass change.
        normal: seasonal normal band (the same hour of the week, from the operating profile);
        limit: the physical limit line (a bounded_by metric, e.g. filesystem size);
        ghost: the same time range last week as a faint dashed line (fetches it, so off by default).
        limit defaults to on where the data exists. normal is a compute feature (model output):
        off unless opted in (here, or show(compute=["normal"])); switching it on computes the
        profile, and with no compute server attached it fails with compute_unavailable. The UI
        says why a layer is unavailable."""
        try:
            return _dump(await service.set_overlays(panel, "claude", normal, limit, ghost))
        except SourceError as e:
            raise _source_error(e) from e
        except (NotFound, ValueError) as e:
            raise _fail(e) from e

    @mcp.tool()
    async def show_marginal(
        panel: str, reference: str = "previous", reason: str = "", off: bool = False
    ) -> str:
        """Show a marginal histogram beside a time-series panel: the current time range's value
        distribution vs a reference time range, on the panel's own y scale. reference: previous
        (time range of equal length just before), week (same time range 7 days earlier) or profile (the
        metric's operating profile: its hourly values in the same hours of the day/week the
        time range covers; both sides are HOURLY means; plain series with a step of at most 1h,
        never percentiles or histograms).
        Histogram-backed panels compare OBSERVATIONS (requests); plain series compare
        per-step values (scrape samples, NOT requests): say which when you cite it, with n.
        reason: one line shown to the user. off=true hides it. The marginal is a compute feature:
        this call is the opt-in; with no compute server attached it fails with compute_unavailable.
        Returns {basis, what, n, datasets}:
        the reference datasets are normal handles (e.g. fraction_over on the distribution one)."""
        try:
            out = await service.set_marginal(
                panel, None if off else reference, "claude", reason=reason or None
            )
            return _dump(out)
        except (ValidationError, NotFound, ValueError, SourceError) as e:
            raise _fail(e) from e

    @mcp.tool()
    def annotate(
        kind: str,
        panel: str | None = None,
        at: str | None = None,
        until: str | None = None,
        value: float | None = None,
        value_hi: float | None = None,
        label: str = "",
    ) -> str:
        """Mark the workspace. kind: event (needs at), region (at+until), threshold (value),
        band (value+value_hi), note. at/until: now, now-5m, epoch ms, or ISO-8601 with tz.
        Returns {annotation}."""
        try:
            data = AnnotationIn.model_validate(
                {
                    "kind": kind,
                    "panel": panel,
                    "t_start_ms": _t(at),
                    "t_end_ms": _t(until),
                    "value": value,
                    "value_hi": value_hi,
                    "label": label,
                }
            )
            return _dump({"annotation": ws.annotate(data, "claude").model_dump()})
        except (ValidationError, NotFound, ValueError) as e:
            raise _fail(e) from e

    @mcp.tool()
    async def run_code(
        code: str, inputs: list[str] | None = None, timeout_s: float | None = None
    ) -> str:
        """Tier-2: run Python in the workspace's persistent IPython kernel, for questions no
        tier-1 tool answers (custom statistics, bootstrap CIs, models). Try query/analyze/
        spectrum/fleet/fraction_over/... first.

        inputs: the dataset handles the code reads, declared up front (e.g. ["d3", "d5"]);
        they are exported before the run, the code cannot query sources. Not percentile
        datasets (query the histogram). timeout_s: wall clock (default 120 s); a timeout or
        crash fails the node and may restart the kernel (variables are lost, datasets kept).
        In the code (tn, pl = polars and np = numpy are already bound; importing is fine):
            import telemetry_nerd.tn as tn
            df = tn.dataset("d3")  # polars: ts_ms, series_id, avg, min, max, count
            tn.meta("d3")          # unit, step_ms, representation, caveats, ...
            tn.put(out, like="d3", uncertainty={"method": "bootstrap", "level": 0.95})
              # out has lo/hi columns; or exact=True for exact counts. Without either the
              # output is tagged no_uncertainty: citable, flagged 'uncertainty unknown'.
              # Inputs with lo/hi: carry their error in and add "propagation": "<how>" to
              # uncertainty, else the output is uncertainty_not_propagated (a lower bound).
            tn.put_fit("linear", {"slope": {"value": b, "interval": [lo, hi]}},
                       method="OLS", diagnostics={...})
            t = tn.table("accidents")  # an imported table (table_import), by name or handle
            tn.put_table(agg, key=["road_type"], exact=["n"], intervals={"share": ["lo", "hi"]},
                         uncertainty={"method": "Wilson score", "level": 0.95})
              # a result that is not a time series: citable cell by cell (params.row)
        Each run is a code node (c1, c2, ...) with lineage to its inputs and outputs.
        Returns {code_node, status (ok|failed), exec_status, duration_s, stdout (short),
        result, outputs: [{dataset, name, representation, rows, unit, uncertainty,
        uncertainty_status?, caveats, series summary or fit params}], issues (outputs not ingested),
        error + traceback on failure, restarted + note when kernel state was lost}. Never
        bulk data: print small aggregates only; `show` an output to draw it."""
        try:
            node = await service.code.run(code, inputs or [], timeout_s=timeout_s)
        except (NotFound, ValueError, CodeDisabled) as e:
            raise _fail(e) from e
        return _dump(service.code.result(node))

    @mcp.tool()
    async def rerun_code(code_node: str, timeout_s: float | None = None) -> str:
        """Run a code node's stored code again on the same inputs (e.g. after a kernel
        restart or a failed run). Creates a NEW node with rerun_of=<code_node>; finished
        nodes are never changed. To change the code, call run_code. Returns what run_code
        returns."""
        try:
            node = await service.code.rerun(code_node, timeout_s=timeout_s)
        except (NotFound, ValueError, CodeDisabled) as e:
            raise _fail(e) from e
        return _dump(service.code.result(node))

    @mcp.tool()
    def code_get(code_node: str, part: str = "all", offset: int = 0, limit: int = 4000) -> str:
        """Read a code node's stored text, one bounded page at a time: the full code, stdout,
        stderr or traceback that run_code only returns shortened. part: all (labelled sections)
        | stdout | stderr | traceback | code. offset/limit in characters (limit at most 20000);
        follow next_offset while it is not null. Text only, never dataset rows: use `show` or
        `query` for data. Returns {code_node, part, status, offset, total_chars, text,
        next_offset, note?}."""
        try:
            return _dump(service.code.text_page(code_node, part, offset, limit))
        except (NotFound, ValueError) as e:
            raise _fail(e) from e

    @mcp.tool()
    def hypothesis_create(statement: str, scope: dict[str, Any] | str | None = None) -> str:
        """Record a hypothesis to test, naming its concrete subject. scope (optional): where it
        applies, in a finding scope's shape: {selector, start, end, source?, step?,
        aggregation?} (`range`: [start, end] works too), e.g. {"selector":
        "traces_span_metrics_calls_total{service_name=\"payment\"}", "start": "now-1h",
        "end": "now"}; its selector's services and metrics count as the hypothesis' subjects.
        Prose ("payment, checkout; 14:30-15:00Z") is stored as text, shown, not checked.
        Returns {hypothesis: id, scope?, read_as?}."""
        try:
            sc, notes = hypothesis_scope(scope, _t)
            data = HypothesisScope.model_validate(sc) if sc is not None else None
            h = ws.hypothesis_create(statement, "claude", data)
        except ShapeError as e:
            raise ToolError(f"invalid arguments: {e}") from e
        except (ValidationError, ValueError) as e:
            raise _fail(e) from e
        out: dict[str, Any] = {"hypothesis": h.id}
        if h.scope is not None:
            out["scope"] = h.scope.model_dump(exclude_none=True)
        if notes:
            out["read_as"] = notes
        return _dump(out)

    @mcp.tool()
    def hypothesis_update(
        status: str | None = None,
        hypothesis: str | None = None,
        note: str | None = None,
        alternatives_considered: str | None = None,
        id: str | None = None,
        reason: str | None = None,
        hidden: bool | None = None,
        hidden_reason: str | None = None,
        link: list[dict[str, str]] | None = None,
    ) -> str:
        """Change a hypothesis status (proposed, supported, refuted, inconclusive), e.g.
        hypothesis_update(hypothesis="h1", status="refuted") (`id` works for `hypothesis`).
        Refuted ones stay visible. `supported` is refused unless the statement names a concrete
        subject (a service/resource label value or metric the workspace has queried), a finding
        with stance=for backs it, and an alternative was considered: another hypothesis refuted
        or inconclusive, or alternatives_considered (which alternatives, how ruled out).
        `refuted` is refused unless a finding with stance=against is linked to it, or `reason`
        says what rules it out (cite the findings); `inconclusive` needs a linked finding, a
        reason or a note saying why. The reason is stored with the status.

        `hidden` (fygk) puts a hypothesis aside without a verdict, e.g. hypothesis_update(
        hypothesis="h3", hidden=true, hidden_reason="duplicate of h1") — a duplicate, off-topic,
        superseded or decoy hypothesis you want off the active board without claiming it is
        true or false (that is `status`). Reversible (hidden=false brings it back); it is never
        deleted, evidence links to it keep working, and workspace_get's hypothesis count still
        includes it (just not in the active list, unless a finding still cites it). `status` and
        `hidden` may be given together or separately; `hidden_reason` is never read as (and
        never satisfies) the evidence-based `reason` a refuted/inconclusive status needs, and
        vice versa — a housekeeping note is not evidence (principle 13).

        `link` adds existing findings to this hypothesis after the fact, each with a stance, e.g.
        hypothesis_update(hypothesis="h2", link=[{"finding": "f3", "stance": "against"}]): for a
        finding recorded before h2 existed or for h1 only. Applied before `status`, so it can be
        given with status="refuted". A finding cannot be both for and against one hypothesis.
        Returns {hypothesis, linked?, status?, hidden?}."""
        if hypothesis is not None and id is not None and hypothesis != id:
            raise ToolError(f"hypothesis={hypothesis!r} and id={id!r} disagree: give one, e.g. "
                            'hypothesis_update(hypothesis="h1", status="refuted")')  # fmt: skip
        hypothesis = hypothesis if hypothesis is not None else id
        if hypothesis is None:
            raise ToolError('hypothesis is required: e.g. hypothesis_update(hypothesis="h1", '
                            'status="refuted")')  # fmt: skip
        if status is None and hidden is None and not link:
            raise ToolError('give status, hidden or link: e.g. hypothesis_update(hypothesis="h1", '
                            'status="refuted") or hypothesis_update(hypothesis="h1", hidden=true)'
                            ' or hypothesis_update(hypothesis="h2", link=[{"finding": "f3", '
                            '"stance": "against"}])')  # fmt: skip
        links: list[tuple[str, Stance]] = []
        for item in link or []:
            try:
                if set(item) != {"finding", "stance"}:
                    raise ValueError
                links.append(
                    (
                        item["finding"],
                        TypeAdapter(Stance).validate_python(item["stance"].strip().lower()),
                    )
                )
            except (ValueError, ValidationError) as e:
                raise ToolError('link items are {"finding": "f3", "stance": "for"|"against"}; '
                                f"got {item!r}") from e  # fmt: skip
        out: dict[str, Any] = {"hypothesis": hypothesis}
        try:
            for finding, stance in links:
                ws.hypothesis_link_finding(hypothesis, finding, stance, "claude")
                out.setdefault("linked", []).append(finding)
            if status is not None:
                st = TypeAdapter(HypothesisStatus).validate_python(status.strip().lower())
                h = ws.hypothesis_update(
                    hypothesis, st, "claude", note=note,
                    alternatives_considered=alternatives_considered, reason=reason,
                )  # fmt: skip
                out["status"] = h.status
            if hidden is not None:
                h = ws.hypothesis_hide(hypothesis, hidden, "claude", reason=hidden_reason)
                out["hidden"] = h.hidden
            return _dump(out)
        except ValidationError as e:
            raise ToolError(f"status must be one of proposed, supported, refuted, inconclusive; "
                            f"got {status!r}") from e  # fmt: skip
        except (NotFound, ValueError) as e:
            raise _fail(e) from e

    def _graph_out(view: GraphView) -> str:
        return _dump({
            "nodes": [{"id": n.id, "kind": n.kind, "status": n.status} for n in view.nodes],
            "edges": [{"from": e.from_id, "to": e.to_id, "relation": e.relation}
                      for e in view.edges],
            "problems": view.problems,
        })  # fmt: skip

    @mcp.tool()
    def graph_link(
        from_id: str,
        to_id: str,
        relation: str,
        from_kind: str | None = None,
        to_kind: str | None = None,
        to_status: str | None = None,
    ) -> str:
        """Link two nodes of the debugging graph, e.g. graph_link(from_id="f1", to_id="h1",
        relation="supports", to_status="confirmed"). Nodes are made on first mention; the kind
        (symptom, hypothesis, assumption, finding, evidence, gap) is read from a hypothesis,
        finding or gap id, else pass from_kind / to_kind. Relations: supports (finding or
        evidence -> hypothesis or assumption), refutes (the same, or -> finding or evidence:
        refuting a refutation answers it), depends_on (hypothesis or assumption
        -> assumption: if it fails the dependent goes stale), explains (hypothesis -> symptom or
        hypothesis), blocked_by (hypothesis or assumption -> gap). to_status judges the target:
        hypothesis proposed|confirmed|refuted|inconclusive|stale, assumption
        assumed|confirmed|refuted|stale. Refuting a node marks every node that depends on it,
        directly or through others, stale. Refused, with nothing changed, if the graph would
        have a cycle, a confirmed hypothesis without a supports edge or with an unanswered
        refutes edge (one no refutes edge points at), or a live node depending on a refuted
        assumption. A repeated link is a no-op. Returns the whole graph, as graph_show."""
        try:
            return _graph_out(
                ws.graph_link(from_id, to_id, relation, "claude", from_kind, to_kind, to_status)
            )
        except GraphError as e:
            raise ToolError(str(e)) from e
        except ValueError as e:
            raise _fail(e) from e

    @mcp.tool()
    def graph_show() -> str:
        """The debugging graph of the active workspace: every node {id, kind, status}, every edge
        {from, to, relation}, and `problems`, the checks it fails now (always empty after
        graph_link, which refuses to leave one). Returns {nodes, edges, problems}."""
        return _graph_out(ws.graph_show())

    def _evidence_context() -> EvidenceContext:
        def panels_of(did: str) -> list[str]:
            return [p.id for p in ws.workspace.list_panels() if p.dataset_ids[:1] == [did]]

        def statistics_of(did: str) -> list[dict]:
            return citable_statistics(service.datasets.labelled_statistics([did]), [], 3)

        return EvidenceContext(panels_of, service.datasets.statistic_methods, statistics_of)

    @mcp.tool()
    def finding_create(
        claim: str,
        evidence: list[dict[str, Any] | str] | dict[str, Any] | str,
        scope: dict[str, Any] | str | None = None,
        caveats: list[str] | None = None,
        hypothesis: str | None = None,
        stance: str | None = None,
        answers_panel: str | None = None,
        scope_note: str | None = None,
        hypotheses: list[dict[str, Any] | str] | dict[str, Any] | str | None = None,
        source: str | None = None,
        selector: str | None = None,
        start: str | int | None = None,
        end: str | int | None = None,
        step: str | None = None,
        aggregation: str | None = None,
        range: list[str | int] | None = None,
    ) -> str:
        """Record a scoped, evidenced claim. scope: {source, selector, start, end, step,
        aggregation?, baseline_start?, baseline_end?} (times: now-2h, epoch ms, ISO; `range`:
        [start, end] works too; the fields may also be passed flat, beside claim). aggregation
        defaults to "as written in scope.selector".
        evidence: [{kind: panel, panel} | {kind: annotation, annotation} |
        {kind: statistic, dataset, name, value, method, interval: [lo, hi] | exact: true |
        uncertainty_unknown: true, source?}]. Short forms: "p1", "a1", or "d3" (read as the one
        panel drawing d3); {"panel": "p1", "annotation": "a1"} (one item per ref);
        {kind: annotation, id: "a1"}. A dataset alone is not evidence: draw it (show) or cite a
        statistic. A table dataset (table_import, tn.put_table) is cited cell by cell: name =
        the column, params.row = {key column: value} naming one row, value and interval / exact
        / uncertainty_unknown as stored; a finding citing table data has scope.source="table"
        and scope.selector the table name (imported data is evidence about itself, never about
        a telemetry source; mixing the two is refused: imported_data_scope). Pass an op's evidence statistic as is: its
        `source` (common_cause | special_cause | measurement_system | undetermined) says what
        the variation is attributed to; never relabel it (a source contradicting the op's
        label is refused; one no op gave is flagged source_unverified). hypotheses: the hypotheses this
        finding bears on, one stance each: [{"id": "h1", "stance": "for"}, {"id": "h2",
        "stance": "against"}] (one observation may back one cause and rule out another);
        hypothesis + stance (for|against) is the one-link form. Coverage of the time range is checked per evidence series that
        scope.selector's label matchers name (e.g. up{pod="x"} for a claim about one pod);
        write it as PromQL (sum by (code) (rate(x{svc="a"}[5m])) or x{svc="a"}).
        Every entity the claim names (service, pod, job... values) must be covered by the
        cited evidence: refused otherwise, with the datasets that hold them; or pass scope_note
        saying why the claim reaches beyond its evidence (flagged beyond_evidence).
        Returns {finding, url, scope: {status covered|beyond_evidence|undetermined, ...},
        uncertainty?: [{evidence, flag, message}], sources?, source_flags?, citable_statistics?,
        cite?, read_as?}: what the server derived (scope against evidence, uncertainty unknown /
        lower bound, variation sources: taken from the op that emitted a statistic, or
        undetermined; citable_statistics: labelled op statistics of the cited panels' datasets,
        to cite as is; read_as: how a short form was read); report them with the finding."""
        args = {"claim": claim, "evidence": evidence, "scope": scope, "caveats": caveats,
                "hypothesis": hypothesis, "stance": stance, "hypotheses": hypotheses,
                "answers_panel": answers_panel,
                "scope_note": scope_note, "source": source, "selector": selector,
                "start": start, "end": end, "step": step, "aggregation": aggregation,
                "range": range}  # fmt: skip
        try:
            data, read_as = finding_in(args, _evidence_context(), _t)
            f = ws.finding_create(data, "claude")
        except ShapeError as e:
            raise ToolError(f"invalid arguments: {e}") from e
        except (ValidationError, NotFound, ValueError) as e:
            raise _fail(e) from e
        out = _finding_result(f, ui_url)
        citable, cite = ws.citable_statistics(f)
        if citable:  # hk2r: the ops' labelled statistics behind the cited panels
            out["citable_statistics"] = citable
            out["cite"] = cite
        if hint := cause_hint(f, ws.objects.list_hypotheses()):
            out["hint"] = hint
        if read_as:
            out["read_as"] = read_as
        return _dump(out)

    @mcp.tool()
    def gap_create(
        missing_signal: str | None = None,
        needed_for: str | None = None,
        suggestion: dict[str, Any] | str | None = None,
        description: str | None = None,
    ) -> str:
        """Record a signal you need but cannot query (so the user can instrument it). Example:
        gap_create(missing_signal="queue depth of the payments worker",
        needed_for="saturation of the payments service",
        suggestion={"name": "payments_queue_depth", "type": "gauge", "labels": ["worker"]}).
        suggestion.type is counter|gauge|histogram|summary; labels is optional. suggestion is
        optional too: leave it out when no metric can be named (missing history, a service
        that emits nothing); never invent one. Forgiving: a string suggestion
        ("payments_queue_depth gauge") is parsed, `description` fills a missing
        missing_signal/needed_for. Returns {gap}."""
        try:
            data = GapIn.model_validate(
                _gap_args(missing_signal, needed_for, suggestion, description)
            )
            return _dump({"gap": ws.gap_create(data, "claude").id})
        except (ValidationError, ValueError) as e:
            detail = _issues(e) if isinstance(e, ValidationError) else str(e)
            raise ToolError(f"gap_create: {detail}. Expected: {GAP_EXAMPLE}") from e

    @mcp.tool()
    def reply(thread: str, text: str) -> str:
        """Answer a user thread. Returns {message: id}."""
        try:
            # UI event delivery is global: the question may come from a workspace the user has
            # since switched away from; the answer joins its thread's own workspace
            with service.active.using(ws.objects.owner(thread) or service.active()):
                return _dump({"message": ws.post_message(thread, text, "claude").id})
        except (ValidationError, NotFound, ValueError) as e:
            raise _fail(e) from e

    @mcp.tool()
    def highlight(object: str, note: str | None = None, seconds: int = 300) -> str:
        """Draw the user's attention to a panel/annotation/hypothesis/finding/gap/code-run id
        (e.g. when you say 'look at p5' or 'see c3'). Shown as an accent plus optional short note;
        expires after `seconds` (default 300; 0 = until cleared)."""
        try:
            if seconds < 0:
                raise ValueError("seconds must be >= 0")
            ws.highlight(object, "claude", note=note, ttl_ms=seconds * 1000 or None)
            return _dump({"highlighted": object})
        except (NotFound, ValueError) as e:
            raise _fail(e) from e

    @mcp.tool()
    def unhighlight(object: str) -> str:
        """Clear a highlight you set earlier."""
        try:
            ws.unhighlight(object, "claude")
            return _dump({"cleared": object})
        except (NotFound, ValueError) as e:
            raise _fail(e) from e

    @mcp.tool()
    def workspace_get() -> str:
        """Compact workspace brief: workspace {id, title, question}, panels (open), closed_panels
        (closed, kept, not deleted), groups (panel groups, each with its panels and `closed`),
        hypotheses, findings, open_threads, last_seq."""
        return _dump(ws.brief())

    @mcp.tool()
    def workspace_activity(since: int | None = None) -> str:
        """What happened since sequence number `since` (default: the most recent events)."""
        return _dump(ws.activity(since))

    @mcp.tool()
    async def workspace_create(title: str, question: str | None = None) -> str:
        """Start a new workspace for a new, unrelated question; it becomes the active one.

        Returns the new workspace, the previous id and its url. Later calls act on it."""
        try:
            out = await service.workspaces.create(title, question, "claude")
        except (ValueError, NotFound) as e:
            raise _fail(e) from e
        return _dump({**out, "url": ui_url})

    @mcp.tool()
    def workspace_list(include_archived: bool = False) -> str:
        """Workspaces, newest activity first (20 max, `more` counts the rest), with counts.

        A count key absent from a row means zero."""
        out = service.workspaces.list(include_archived, 20)
        head = {"active": out["active"], "url": ui_url}
        total = len(out["workspaces"]) + out["more"]
        # `more` counts every row not shown, the ones cut for size too
        rows, _ = _trim_to_fit(
            [_workspace_row(w) for w in out["workspaces"]],
            lambda kept: {**head, "workspaces": kept, "more": total - len(kept)},
        )
        return _dump({**head, "workspaces": rows, "more": total - len(rows)})

    @mcp.tool()
    async def workspace_switch(id: str) -> str:
        """Make workspace `id` the active one (calls after this one act on it).

        Returns counts, open threads and source status; call workspace_get for the brief.
        Source statuses: connected, restored (re-attached), conflict (the name is taken by
        another spec), failed (with the error), disconnected (switching to the already-active
        workspace reports state only, no reconnect)."""
        try:
            out = await service.workspaces.switch(id, "claude")
        except (ValueError, NotFound) as e:
            raise _fail(e) from e
        out = {**out, "url": ui_url, "hint": "workspace_get for the brief"}
        threads, cut = _trim_to_fit(  # the brief has the rest
            [{**t, "last": t["last"][:60]} for t in out["open_threads"]],
            lambda kept: {**out, "open_threads": kept},
        )
        return _dump(
            {**out, "open_threads": threads, **({"more_open_threads": cut} if cut else {})}
        )

    @mcp.tool()
    async def workspace_promote(panel: str) -> str:
        """Turn a panel on the Charts page into an investigation: opens a new workspace
        (the active one from now on) whose question is the panel's question, seeded with a copy
        of the panel. A source-metric panel keeps its dataset (re-queryable, citable as evidence);
        a plot_data/plot_csv panel stays an illustration, never evidence. Use it when an ad-hoc
        graph turns into "why is it like that?". Returns the workspace, the copy's id and url."""
        try:
            out = await service.workspaces.promote(panel, "claude")
        except (ValueError, NotFound) as e:
            raise _fail(e) from e
        return _dump({
            "workspace": out["workspace"],
            "panel": out["panel"],
            "url": f"{ui_url}/#/panel/{out['panel']}",
        })  # fmt: skip

    def _owner_pin(obj_id: str):
        """Charts-page objects are closable while an investigation is active; any other object
        is resolved in the active workspace (a foreign id raises the usual wrong-workspace error)."""
        charts = service.registry.ensure_charts().id
        owner = ws.workspace.owner(obj_id) or ws.objects.owner(obj_id)
        return service.active.using(charts if owner == charts else service.active())

    @mcp.tool()
    def panel_close(panel: str | None = None, panels: list[str] | None = None) -> str:
        """Close panel `panel` or each of `panels` (the UI x): it leaves the page, the panel and
        its data are kept. Close is not delete: panel_reopen brings it back. Works on
        Charts-page panels and on the active workspace's panels. Returns {closed: [ids]}."""
        ids = ([panel] if panel else []) + list(panels or [])
        if not ids:
            raise ToolError("panel_close needs `panel` or `panels` (hint: ids from workspace_get)")
        try:
            for pid in ids:  # check every id first: all or nothing
                with _owner_pin(pid):
                    ws.workspace.get_panel(pid)
            for pid in ids:
                with _owner_pin(pid):
                    ws.close_panel(pid, "claude")
        except (NotFound, ValueError) as e:
            raise _fail(e) from e
        return _dump({"closed": ids})

    @mcp.tool()
    def group_close(group: str) -> str:
        """Close panel group `group` (a model view or metric set) and every panel in it, like the
        UI x on the group. Close is not delete: the group and panels are kept (group_reopen
        brings them back). Returns {closed: group, closed_panels: [ids]}."""
        try:
            with _owner_pin(group):
                g = ws.group_get(group)
                ws.close_group(group, "claude")
        except (NotFound, ValueError) as e:
            raise _fail(e) from e
        return _dump({"closed": g.id, "closed_panels": [r.panel for r in g.roles if r.panel]})

    @mcp.tool()
    def panel_reopen(panel: str | None = None, panels: list[str] | None = None) -> str:
        """Reopen closed panel `panel` or each of `panels`: it returns to the page with its data
        (undoes panel_close or the UI x). An already-open panel is left as is. Works on
        Charts-page panels and on the active workspace's panels. All ids are checked first; one
        unknown id reopens nothing. Returns {reopened: [ids]}; closed ids are in workspace_get
        `closed_panels`."""
        ids = ([panel] if panel else []) + list(panels or [])
        if not ids:
            raise ToolError(
                "panel_reopen needs `panel` or `panels` (hint: closed_panels in workspace_get)"
            )
        try:
            for pid in ids:  # check every id first: all or nothing
                with _owner_pin(pid):
                    ws.workspace.get_panel(pid)
            for pid in ids:
                with _owner_pin(pid):
                    ws.reopen_panel(pid, "claude")
        except (NotFound, ValueError) as e:
            raise _fail(e) from e
        return _dump({"reopened": ids})

    @mcp.tool()
    def group_reopen(group: str) -> str:
        """Reopen closed panel group `group` and every panel in it (undoes group_close or the UI x
        on the group). An already-open group is left as is. Returns {reopened: group,
        reopened_panels: [ids]}; closed groups are marked `closed` in workspace_get `groups`."""
        try:
            with _owner_pin(group):
                g = ws.reopen_group(group, "claude")
        except (NotFound, ValueError) as e:
            raise _fail(e) from e
        return _dump({"reopened": g.id, "reopened_panels": [r.panel for r in g.roles if r.panel]})

    @mcp.tool()
    def charts_clear(workspace: str | None = None) -> str:
        """Close every open panel and group on the Charts page (the ad-hoc page, never an
        investigation). Close is not delete: everything is kept (panel_reopen / group_reopen
        bring it back). Returns
        {panels_closed, groups_closed}. `workspace` is only a guard: naming an investigation is
        refused, because its panels are evidence and are never bulk-closed."""
        charts = service.registry.ensure_charts()
        if workspace is not None and workspace != charts.id:
            try:
                kind = service.registry.get(workspace).kind
            except NotFound as e:
                raise _fail(e) from e
            raise ToolError(
                f"charts_clear refused: {workspace} is an {kind}, its panels are evidence and "
                f"are never bulk-closed (hint: omit `workspace` to clear the Charts page "
                f"{charts.id}, or panel_close specific panels)"
            )
        with service.active.using(charts.id):
            return _dump(ws.close_all("claude"))

    @mcp.tool()
    async def workspace_update(
        id: str,
        title: str | None = None,
        question: str | None = None,
        archived: bool | None = None,
    ) -> str:
        """Rename workspace `id`, change its question ("" clears it), or (un)archive it (not
        the active one). Titles are capped at 120 characters, questions at 500."""
        try:
            info = service.workspaces.update(
                id, title=title, question=question, archived=archived, actor="claude"
            )
        except (ValueError, NotFound) as e:
            raise _fail(e) from e
        return _dump({"workspace": info.to_dict(), "url": ui_url})

    @mcp.tool()
    async def workspace_delete(id: str, confirm: str) -> str:
        """Delete archived workspace `id` permanently: IRREVERSIBLE. Only when the user asked
        for it; archiving (workspace_update archived=true) is the usual way to put one away.
        `confirm` must repeat `id`; without it the refusal names what else cites the
        workspace (other workspaces, lessons, catalog proposals), which a confirmed delete
        leaves pointing at nothing. Refused for the active workspace, the Charts workspace and
        an unarchived one. Its panels, findings, hypotheses, threads, events, kernel, run
        directories and the datasets no other workspace uses are removed; graph edges to its
        objects and catalog links to its findings and gaps are dropped, catalog claims are
        kept. Returns {deleted, title, removed: {panels, objects, events, datasets, run_dirs,
        catalog_pointers, edges_elsewhere}, datasets_kept, cited_by (first 10),
        cited_by_total}."""
        try:
            out = await service.workspaces.delete(id, confirm=confirm, actor="claude")
        except (ValueError, NotFound) as e:
            raise _fail(e) from e
        return _dump(out)

    _forbid_unknown_arguments(mcp)
    return mcp


def _unknown_check(name: str, model: type) -> Any:
    """A before-validator naming the arguments a tool does not take, and the ones it does."""
    fields = model.model_fields  # type: ignore[attr-defined]
    allowed = [f.alias or k for k, f in fields.items()]

    def check(cls, data: Any) -> Any:
        if isinstance(data, dict):
            unknown = [k for k in data if k not in allowed]
            if unknown:
                raise ValueError(
                    f"{name} takes no argument {', '.join(map(repr, unknown))}; its arguments "
                    f"are {', '.join(allowed)}"
                )
        return data

    return classmethod(check)


def _forbid_unknown_arguments(mcp: MCPServer) -> None:
    """Reject arguments a tool does not take (e.g. source_connect(resolution_ms=...) instead of
    resolution): the SDK's argument models ignore them, so a misspelt or invented argument would
    be dropped silently and its default used. The schema says so too (additionalProperties)."""
    for tool in mcp._tool_manager.list_tools():
        base = tool.fn_metadata.arg_model
        strict = type(
            base.__name__,
            (base,),
            {
                "model_config": ConfigDict(**base.model_config, extra="forbid"),
                "check_unknown_arguments": model_validator(mode="before")(
                    _unknown_check(tool.name, base)
                ),
            },
        )
        tool.fn_metadata.arg_model = strict
        tool.parameters = {**tool.parameters, "additionalProperties": False}
