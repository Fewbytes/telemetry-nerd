"""One operation layer shared by MCP, HTTP, and (later) the tier-2 `tn` library."""

from __future__ import annotations

import asyncio
import json
import logging
import math
import os
import tempfile
import time
import webbrowser
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field
from datetime import datetime
from pathlib import Path
from typing import Any

import polars as pl

from telemetry_nerd.analysis.distlod import window_histogram
from telemetry_nerd.analysis.exprkind import (
    QUANTILE_HINT,
    RATE_INTERVAL,
    analyze,
    expand,
    has_division,
    histogram_source,
    looks_like_histogram,
    min_samples,
)
from telemetry_nerd.analysis.filters import FilterSpec
from telemetry_nerd.analysis.fraction import comparison, fraction_over, wilson
from telemetry_nerd.analysis.outcome import OUTCOME_LABELS, add_matcher, candidate_labels, classify
from telemetry_nerd.analysis.profile_reference import hourly_means
from telemetry_nerd.analysis.quantile import attach_counts
from telemetry_nerd.analysis.reference import reference_window
from telemetry_nerd.analysis.resample import lod
from telemetry_nerd.analysis.samples import characteristic_range, pool, scan_series
from telemetry_nerd.analysis.sources import measurement_items
from telemetry_nerd.catalog.family_query import SLOT, FamilyQueryRefused
from telemetry_nerd.catalog.family_query import rewrite as rewrite_families
from telemetry_nerd.catalog.profiles import ProfileStore
from telemetry_nerd.catalog.rules import facts_from_claims
from telemetry_nerd.charts.cautious import (
    TypeCaution,
    caution_messages,
    only_rises,
    type_caution,
)
from telemetry_nerd.charts.context_lines import (
    ContextSpec,
    headroom,
    line_expr,
    percent_of_limit,
    swap_metric,
)
from telemetry_nerd.charts.dataview import SignalViews, offered_views
from telemetry_nerd.charts.derived_bounds import derive_bounds
from telemetry_nerd.charts.mergeability import NONMERGEABLE_CAVEAT
from telemetry_nerd.charts.series_cut import (
    NO_NORMAL,
    RANK_TEXT,
    cut_note,
    member_label,
    names,
    rank,
    split,
)
from telemetry_nerd.charts.spec import (
    LINE_SERIES_BUDGET,
    MAX_WINDOWS,
    RATIO_BARS,
    SPECTRAL_MARKS,
    WINDOW_MARKS,
    AssertedBounds,
    AssertedMetricType,
    AutoForm,
    BarSpec,
    ChartSpec,
    GroupRef,
    Layer,
    Marginal,
    Reference,
    ValidationIssue,
    Window,
    YContext,
    YLimit,
    YProfile,
    YReframe,
    YTypical,
    auto_spec,
    validate,
)
from telemetry_nerd.charts.unit_check import check_unit
from telemetry_nerd.charts.units import (
    infer_unit_with_provenance,
    metric_names,
    nonmergeable_uses,
    raw_counters,
)
from telemetry_nerd.charts.ycontext import (
    NATURAL,
    counter_rate_metric,
    counter_rate_parts,
    natural_range,
    selector_parts,
)
from telemetry_nerd.charts.yview import value_stats
from telemetry_nerd.compute.client import RemoteCompute, RemotePanelCompute
from telemetry_nerd.compute.inputs import InputCache
from telemetry_nerd.compute.pool import ComputePool, shared_pool
from telemetry_nerd.core.binding_ops import BindingOps
from telemetry_nerd.core.bucket_heatmap import bucket_heatmap_columns
from telemetry_nerd.core.card_payload import (
    MAX_METRICS,
    gap_pct,
    profile_card,
)
from telemetry_nerd.core.code_ops import CodeOps, build_runs
from telemetry_nerd.core.code_outputs import (
    code_caveat,
    refuse_estimate,
    refuse_requery,
)
from telemetry_nerd.core.entity_ops import EntityOps
from telemetry_nerd.core.events import Actor, EventLog
from telemetry_nerd.core.fleet_ops import FleetOps
from telemetry_nerd.core.inline_series import (
    INLINE_EXPR,
    INLINE_NODE,
    INLINE_OUTPUT,
    INLINE_SOURCE,
    SAMPLE_EXPR,
    SAMPLE_OUTPUT,
    InlineSeries,
    inline_data,
    parse_inline_series,
)
from telemetry_nerd.core.littles_ops import LittlesOps
from telemetry_nerd.core.metric_set import METRIC_SET_KIND, parse_metric_set, shared_calendar_label
from telemetry_nerd.core.panel_compute import (
    ANALYSIS_MARKS,
    REQUIRED,
    ComputeUnavailable,
    PanelCompute,
    show_features,
    unavailable_layer,
    wanted,
)
from telemetry_nerd.core.panel_compute import recorded as _recorded
from telemetry_nerd.core.panel_payloads import (
    ghost_payload,
    heatmap_panel_data,
    histogram_panel_data,
    index_payload,
    limit_payload,
    rug_payload,
    series_labels,
    series_payload,
    without_data,
)
from telemetry_nerd.core.plot_csv import csv_inline_series, parse_plot_csv
from telemetry_nerd.core.plot_table import (
    CUMULATIVE_KINDS,
    MAX_MATRIX_SIDE,
    PlotTable,
    check_bar_shape,
    check_bar_values,
    check_cumulative_shape,
    check_kind,
    check_line_series_count,
    check_matrix_rows,
    parse_plot_array,
    parse_plot_columns,
    parse_plot_matrix,
    ratio_suspicion,
    ratio_warning,
    with_time_axis,
)
from telemetry_nerd.core.presence import PresenceRegistry
from telemetry_nerd.core.profiles import ProfileService
from telemetry_nerd.core.retro_ops import RetroOps
from telemetry_nerd.core.sample_bar import sample_bar_payload
from telemetry_nerd.core.sample_cumulative import sample_cumulative_payload
from telemetry_nerd.core.sample_heatmap import sample_heatmap_payload
from telemetry_nerd.core.sample_histogram import sample_histogram_payload
from telemetry_nerd.core.seasonal_dist_ops import SeasonalDistOps
from telemetry_nerd.core.seasonal_ops import SeasonalOps, seasonal_hint
from telemetry_nerd.core.series_diagnostics import (
    SeriesDiagnostics,
    resolve_baseline,
    wants_history,
)
from telemetry_nerd.core.series_interval import interval_note, query_series_interval
from telemetry_nerd.core.signal_ops import SignalOps
from telemetry_nerd.core.summary import absence_note, summarize, summarize_distribution
from telemetry_nerd.core.tables import TableImportError, read_import
from telemetry_nerd.core.tables import summary as table_summary
from telemetry_nerd.core.uncertainty import mark_statistics
from telemetry_nerd.core.verdict_ops import VerdictOps
from telemetry_nerd.core.workspace_service import WorkspaceService
from telemetry_nerd.core.workspaces import DeleteDeps, WorkspaceOps
from telemetry_nerd.datasets.cache import SeriesCache
from telemetry_nerd.datasets.store import (
    TABLE,
    TABLE_SOURCE,
    DatasetMeta,
    DatasetStore,
    Lineage,
    is_code_expr,
)
from telemetry_nerd.exchange.fmt import NO_UNCERTAINTY, UNCERTAINTY_STATUS
from telemetry_nerd.exchange.fmt import check_name as fmt_check_name
from telemetry_nerd.kernels.manager import KernelManager
from telemetry_nerd.model.bucket_state import STATE_SCHEMA, coarsen, grid
from telemetry_nerd.model.caveats import (
    Caveat,
    Where,
    from_bucket_state,
    interval_caveats,
    runs,
    series_name,
)
from telemetry_nerd.model.companions import (
    SOURCE_AGGREGATED,
    dataset_bundle,
    settle_unobserved,
    supplied_states,
)
from telemetry_nerd.model.discovery import MetricType
from telemetry_nerd.model.distribution import DIST_N_MIN
from telemetry_nerd.model.errors import NotFound
from telemetry_nerd.model.member_gaps import MemberGap, gap_caveat, member_gaps, presence_expr
from telemetry_nerd.model.series import FetchResult
from telemetry_nerd.model.time import (
    TimeRange,
    format_duration,
    iso,
    now_ms,
    parse_duration,
    parse_time,
)
from telemetry_nerd.sources.base import (
    LimitExceeded,
    Source,
    SourceError,
    SourceUnavailable,
    language_of,
)
from telemetry_nerd.sources.esquery import EsQuery
from telemetry_nerd.sources.oauth import (
    CallbackListener,
    TokenProvider,
    issuer_key,
    load_token,
    oauth_login,
    token_path,
)
from telemetry_nerd.sources.registry import SourceRegistry
from telemetry_nerd.sources.spec import RESERVED_NAMES, OAuthRef, SourceSpec
from telemetry_nerd.workspace.models import GroupRole, PanelGroup
from telemetry_nerd.workspace.registry import WorkspaceRegistry
from telemetry_nerd.workspace.scope import ActiveWorkspace
from telemetry_nerd.workspace.store import Panel, WorkspaceStore

_NICE_STEPS = [parse_duration(s) for s in ("1s", "2s", "5s", "10s", "15s", "30s", "1m", "2m",
                                            "5m", "10m", "15m", "30m", "1h", "2h", "6h", "12h",
                                            "1d")]  # fmt: skip


def auto_step(rng: TimeRange, resolution_ms: int, target_buckets: int = 600) -> int:
    wanted = max((rng.end_ms - rng.start_ms) / target_buckets, resolution_ms)
    return next((s for s in _NICE_STEPS if s >= wanted), _NICE_STEPS[-1])


MAX_BUCKETS_PER_QUERY = 50_000
RESOLUTION_RETRY_MS = 60_000  # an unlearned source re-probes its scrape spacing at most this often
_logger = logging.getLogger(__name__)
DEFAULT_SCAN = 25
MAX_SCAN = 100  # queries per scan call: a scan is never "all metrics"
SCAN_BUDGET_S = 60.0
SCAN_POINTS = 120  # samples per series aimed for
SCAN_CANDIDATES = 20  # prefix candidates considered per allowed query (many may be fresh)
SCAN_FRESH_MS = 86_400_000
MIN_SCAN_WINDOW_MS = 300_000
MAX_SCAN_WINDOW_MS = 6 * 3_600_000
SCRAPE_CACHE_MS = 3_600_000  # a measured scrape interval is reused for an hour
PROFILE_WAIT_S = 8.0  # how long `show` waits for a first-view operating profile
DAY_MS = 86_400_000
DIST_TARGET_COLUMNS = 300


def _align_within_limit(rng: TimeRange, step_ms: int, noun: str) -> TimeRange:
    """Align the range to the step and refuse more than MAX_BUCKETS_PER_QUERY of them."""
    rng = rng.align(step_ms)
    count = (rng.end_ms - rng.start_ms) // step_ms + 1
    if count > MAX_BUCKETS_PER_QUERY:
        raise LimitExceeded(
            f"{count} {noun} exceeds {MAX_BUCKETS_PER_QUERY} per query",
            hint="use a coarser step or a shorter range",
        )
    return rng


def _edge_text(v: float) -> float | str:
    return ("+Inf" if v > 0 else "-Inf") if math.isinf(v) else v


def _round_sig(v: float) -> float:
    return float(f"{v:.4g}")


_NICE_SEGMENTS = [m * 60_000 for m in (5, 10, 15, 30, 60, 120, 180, 360, 720, 1440, 2880)]


def _auto_segment(span_ms: int, step_ms: int) -> int:
    """Nice duration nearest span/16, clamped to [16 steps, span/4]."""
    want = span_ms / 16
    seg = min(_NICE_SEGMENTS, key=lambda s: abs(s - want))
    return int(min(max(seg, 16 * step_ms), span_ms // 4))


class ChartRejected(Exception):
    def __init__(self, issues: list[ValidationIssue]) -> None:
        super().__init__("; ".join(f"[{i.rule}] {i.message}" for i in issues))
        self.issues = issues


@dataclass(frozen=True)
class AssertedFacts:
    """What a plot_* caller vouches for beyond the unit: the metric type and natural bounds.
    `show` records them as caller-supplied provenance on the panel's y axis."""

    metric_type: MetricType | None = None
    bounds_lo: float | None = None
    bounds_hi: float | None = None

    def show_kwargs(self) -> dict:
        return {
            "metric_type": self.metric_type,
            "bounds_lo": self.bounds_lo,
            "bounds_hi": self.bounds_hi,
        }


NOTHING_ASSERTED = AssertedFacts()


@dataclass(frozen=True)
class ShowResult:
    panel: Panel
    issues: list[ValidationIssue]
    reused: bool = False  # an open distribution panel of the same data switched its view (ferf)


def _inline_lineage(output: str, actor: Actor, drawn_from: str | None = None) -> Lineage:
    """Provenance of values the caller supplied: a code output, so nothing re-fetches it.
    `drawn_from`: the table dataset whose columns they are (plot_data(table=...))."""
    return Lineage(
        producer={
            "kind": "code",
            "node": INLINE_NODE,
            "output": output,
            "description": f"values of table {drawn_from}, drawn by {actor}"
            if drawn_from
            else f"values supplied inline by {actor}, not queried",
        },
        parents=(drawn_from,) if drawn_from else (),
    )


def _refuse_derived_rescope(panel_id: str, meta: DatasetMeta, spec: ChartSpec) -> None:
    """A filter output keeps its parent's expr: re-querying that expr over a new range would
    silently show the raw, unfiltered signal under the same question (bead aqk)."""
    if meta.derived is not None or spec.signal is not None:
        raise ValueError(
            f"rescope_unsupported_for_derived: {panel_id} is a derived/filtered panel; rescope "
            "does not yet re-run its derivation (hint: create a new panel over the new range "
            "and re-apply the filter)"
        )


def _bounds_text(lo: float | None, hi: float | None) -> str:
    """The catalog's notation where it has one, else an interval."""
    for text, rng in NATURAL.items():
        if rng == (lo, hi) and text != "none":
            return text
    return f"[{'-∞' if lo is None else f'{lo:g}'}, {'∞' if hi is None else f'{hi:g}'}]"


#: appended to an asserted unit's provenance when there is no catalog to check it against
UNCHECKED_NO_CATALOG = "unit supplied by caller, unchecked: no catalog"


@dataclass
class TelemetryService:
    sources: SourceRegistry
    cache: SeriesCache
    datasets: DatasetStore
    workspace: WorkspaceStore
    log: EventLog
    ws: WorkspaceService
    #: the daemon's active workspace; the scope every workspace store reads (spec D4)
    active: ActiveWorkspace
    registry: WorkspaceRegistry
    data_dir: Path
    clock: Callable[[], int] = now_ms
    #: bridge presence, stamped by this service's clock (zek0.3)
    presence: PresenceRegistry = field(init=False)
    signal: SignalOps = field(init=False)
    diagnostics: SeriesDiagnostics = field(init=False)
    profiles: ProfileService = field(init=False)
    seasonal: SeasonalOps = field(init=False)
    fleets: FleetOps = field(init=False)
    littles: LittlesOps = field(init=False)
    _scrape_cache: dict = field(default_factory=dict, init=False, repr=False)
    #: source name -> clock ms of the last resolution probe (unlearned sources retry lazily)
    _resolution_tried: dict = field(default_factory=dict, init=False, repr=False)
    #: compute a T1 operating profile in the background when a time-series panel is shown
    auto_profile: bool = False
    #: tier-2 kernels (spec §5.2); None when tier-2 is not wired (tests, tools)
    kernels: KernelManager | None = None
    #: tier-2 run directories (<data_dir>/runs); None when tier-2 is not wired
    runs_root: Path | None = None
    #: a catalog.db backs the catalog (t2e5.9); False: TN_CATALOG=off, an empty in-memory one
    #: stands in, the UI hides its catalog pages and asserted units are marked unchecked
    catalog_enabled: bool = True
    #: compute attached (t2e5.7): False is agent-only mode, where every compute opt-in fails with
    #: compute_unavailable (spec 4.3); `compute` is the seam t2e5.8 moves out of the process
    compute_attached: bool = True
    compute: PanelCompute | None = field(init=False)
    #: the worker pool behind every compute call (spec P1); None: the process-wide pool from
    #: the environment (TN_COMPUTE, TN_COMPUTE_WORKERS, ...), shared by every service of the process
    compute_pool: ComputePool | None = None
    #: the daemon side of every compute call: exports, lookups, the pool (spec 2.6)
    remote: RemoteCompute = field(init=False)
    _prewarmed: bool = field(default=False, init=False, repr=False)
    code: CodeOps = field(init=False)
    bindings: BindingOps = field(init=False)
    verdicts: VerdictOps = field(init=False)
    entity_index: EntityOps = field(init=False)
    workspaces: WorkspaceOps = field(init=False)
    retro: RetroOps = field(init=False)

    def __post_init__(self) -> None:
        self.presence = PresenceRegistry(self.clock)
        if self.compute_pool is None:
            self.compute_pool = shared_pool()
        self.remote = RemoteCompute(self, self.compute_pool, self._input_cache)
        self.datasets.on_delete.append(self.remote.forget)
        self.compute = RemotePanelCompute(self.remote) if self.compute_attached else None
        self.ws.current = self._current_workspace
        self.workspaces = WorkspaceOps(
            self.registry, self.active, self.log, self.sources, self.source_connect,
            self.ws.open_threads, self.workspace,
            DeleteDeps(
                self.workspace.connection, self.datasets, self._stop_kernel,
                lambda node: self.code.remove_run_dir(node),
            ),
        )  # fmt: skip
        self.bindings = BindingOps(self)
        self.retro = RetroOps(self.ws, self.active)
        self.verdicts = VerdictOps(self)
        self.entity_index = EntityOps(
            self._source, self.clock, self.ws.binding_suggest, self.ws.workspace.record_listing
        )
        self.signal = SignalOps(self.datasets, self.ws.catalog_facts)
        self.diagnostics = SeriesDiagnostics(
            self.signal, lambda *a: self.profiles.seasonal_excluding(*a), self.query,
            lambda *a: self.profiles.counts_excluding(*a),
        )  # fmt: skip
        self.profiles = ProfileService(
            self.sources,
            self.cache,
            ProfileStore(self.workspace.connection),
            self.ws,
            self.clock,
            compute_stats=self._profile_stats,
        )
        self.seasonal = SeasonalOps(self.datasets, self.signal, self.query, self._profile_periods)
        self.seasonal_dist = SeasonalDistOps(self.datasets, self.query_distribution)
        self.fleets = FleetOps(self.datasets, self.signal, self.ws.catalog_facts)
        self.littles = LittlesOps(
            self.datasets, self.query, lambda s: self._source(s).resolution_ms,
            self.ws.catalog_facts, self.ws.catalog.has_metric,
            lambda s: bool(self.ws.catalog.names(s, None, 1)), self._littles_binding, self.clock,
            self._histogram_family, lambda s: getattr(self._source(s), "flavor", None),
            lambda s, sel, at: self._source(s).scrape_interval(sel, at),
            lambda s: language_of(self._source(s)),
            claims_facts=self.ws.catalog_facts_claims_only,
            series_interval=lambda s, e: query_series_interval(self._source(s), e, self.clock()),
        )  # fmt: skip
        self.littles.summary_hook = lambda cfg: self.remote.littles_summary(cfg)
        self.verdicts.judge_hook = lambda job: self.remote.verdict_judge(job)
        self.code = CodeOps(
            self.datasets, self.ws, self.log, self.kernels,
            build_runs(self.datasets, self.ws, self.runs_root), self.clock,
            scope=self.active, workspace_ids=self.registry.ids, using=self.active.using,
        )  # fmt: skip

    def _input_cache(self) -> InputCache:
        """The compute input exports (spec 3.4): <data_dir>/compute, or TN_COMPUTE_SCRATCH."""
        scratch = os.environ.get("TN_COMPUTE_SCRATCH")
        if scratch:
            root = Path(scratch)
        elif self.data_dir is not None:
            root = Path(self.data_dir) / "compute"
        else:  # a service without a data dir (tests): a scratch dir of its own
            root = Path(tempfile.mkdtemp(prefix="tn-compute-"))
        return InputCache(root, self.datasets)

    def compute_status(self) -> dict:
        """/api/health's `compute` (spec 5.1): state, version, python, workers, reason."""
        if self.compute is None:
            return {"state": "disabled", "reason": "disabled", "workers": 0}
        st = self.compute_pool.status()  # type: ignore[union-attr]
        return {k: v for k, v in st.to_dict().items() if v is not None}

    def _profile_stats(self, result, **kw):
        self._need_compute("operating_profile", plain="show the dataset without its profile")
        return self.remote.profile_stats(result, **kw)

    async def _stop_kernel(self, wid: str) -> None:
        if self.kernels is not None:
            await self.kernels.shutdown(wid)

    def _need_compute(self, *features: str, plain: str = "drop the compute opt-in") -> None:
        """Spec 4.3: a call that opts in to a compute feature while no compute is attached fails
        with compute_unavailable; it is never drawn plain instead."""
        if self.compute is None:
            raise ComputeUnavailable(features, plain)

    def _need_model(self, tool: str) -> None:
        """A tool that runs a model (spec 5.4 "Compute"), in agent-only mode (TN_COMPUTE=off)."""
        self._need_compute(tool, plain="show the dataset with a plain mark")

    def _current_workspace(self) -> dict:
        info = self.registry.get(self.active())  # the pinned workspace, not the live pointer
        return {"id": info.id, "title": info.title, "question": info.question, "kind": info.kind}

    def _littles_binding(self, source: str, key: str):
        found = self.ws.relations.bindings("catalog", source, kind="littles_law")
        hit = [b for b in found if b.key == key]
        if hit:
            return hit[0]
        keys = ", ".join(repr(b.key) for b in found) or "none yet"
        raise ValueError(
            f"no littles_law binding with key {key!r} on {source!r} (bound keys: {keys}; a "
            "binding_suggest id is not a key: binding_accept it, then pass its key; or pass "
            "arrival_rate, latency and concurrency)"
        )

    def _histogram_family(self, source: str, metric: str) -> list[str] | None:
        if not self.ws.catalog.has_metric(source, metric):
            return None
        h = self.ws.catalog_entry(source, metric).fields.get("histogram_family")
        return list(h.value) if h is not None and h.value else None

    async def check_littles_law(self, actor: Actor = "claude", **kw) -> dict:
        """L vs lambda W per window and group, with a propagated interval (czt.2)."""
        self._need_model("check_littles_law")
        await self.ensure_resolution(kw.get("source", "default"))
        if kw.get("concurrency_source"):
            await self.ensure_resolution(kw["concurrency_source"])
        return await self.littles.check(actor=actor, **kw)

    def _profile_periods(self, source: str, expr: str) -> list[str]:
        p = self.profiles.cached(source, expr)
        if p is None:
            return []
        return sorted({s.seasonal.period for s in p.series if s.seasonal is not None})

    async def compare_seasonal(
        self,
        dataset_id: str,
        cycles: list[str] | None = None,
        tz: str = "UTC",
        exclude: list[str] | None = None,
        actor: Actor = "claude",
        threshold: float | None = None,
    ) -> dict:
        """Now vs the same phase of previous cycles, band from their spread (lkn.2); latency
        (percentile series or distributions): the histogram per cycle (lkn.7)."""
        meta = self.datasets.meta(dataset_id)
        refuse_estimate(self.datasets, meta, "compare_seasonal")
        refuse_requery(
            meta, "compare_seasonal (previous cycles of the same query)",
            "give the code the previous cycles as inputs and compare there, or compare_seasonal "
            "an input dataset",
        )  # fmt: skip
        self._need_model("compare_seasonal")
        if SeasonalDistOps.applies(meta):
            plan = await self.seasonal_dist.plan(dataset_id, cycles, tz, exclude, actor)
            out, last = self.remote.seasonal_dist_judge(dataset_id, plan, threshold)
            self.seasonal_dist.remember(dataset_id, last)
            # the statistics rest on the dataset, the fresh "now" fetch and the cycles that
            # feed the band (kept ones; excluded cycles do not, and a series missing from a
            # cycle has a placeholder without a dataset): any of unknown uncertainty makes them
            # a lower bound (8qt)
            used = [dataset_id, out["histogram"]["now"]] + [
                c["dataset"]
                for s in out["series"]
                for c in s["reference"]["cycles"]
                if c.get("dataset")
            ]
            before = set(out["caveats"])
            mark_statistics(out, self.datasets, used)
            # in caveat order, not set order (string hashing is per process, n3sv)
            for c in [c for c in out["caveats"] if c not in before]:  # spec 5.4: measurement's
                for s in out["series"]:
                    s["variation"] += measurement_items([c])
            return self._note_empty_seasonal(out, meta)
        cfg = await self.seasonal.fetch(dataset_id, cycles, tz, exclude, actor)
        # the band is the cycles' own spread; the input's declared error is not folded in
        out = mark_statistics(
            self.remote.seasonal_summary(dataset_id, cfg), self.datasets, [dataset_id]
        )
        return self._note_empty_seasonal(out, meta)

    @staticmethod
    def _note_empty_seasonal(out: dict, meta: DatasetMeta) -> dict:
        """A comparison with no series says what that does not show (bead telemetry-nerd-5wb)."""
        if not out["series"]:
            win = out["window"]
            out["empty_result"] = absence_note(meta.source, meta.expr, [win["start"], win["end"]])
        return out

    def fleet(
        self,
        dataset_id: str,
        by: list[str] | None = None,
        scale: str = "auto",
        normalise: str = "none",
        band_window: int | None = None,
    ) -> dict:
        """Many series of one metric as a group: spread, outlying members, churn (lkn.3)."""
        self._need_model("fleet")
        out = self.remote.fleet_summary(dataset_id, by, scale, normalise, band_window)
        self.fleets.remember(dataset_id, by, scale, normalise, band_window)
        return mark_statistics(out, self.datasets, [dataset_id])

    def seasonal_suggestion(self, dataset_id: str, mark: str = "auto") -> str | None:
        """Hint for `show`: the cached operating profile has a daily/weekly seasonal model."""
        meta = self.datasets.meta(dataset_id)
        if mark != "auto" or meta.representation != "bucket_agg" or meta.derived or meta.code_node:
            return None
        periods = self._profile_periods(meta.source, meta.expr)
        if not {"hour_of_day", "hour_of_week"} & set(periods):
            return None
        cyc = "week" if "hour_of_week" in periods else "day"
        return (
            f"the operating profile is seasonal ({', '.join(periods)}): ask whether now is "
            f'unusual for this time of {cyc} with compare_seasonal("{dataset_id}")'
        )

    def _source(self, name: str) -> Source:
        src = self.sources.get(name)
        if src is None:
            raise SourceError(
                f"unknown source {name!r}",
                hint=(
                    f"available sources: {', '.join(sorted(self.sources)) or 'none'}; "
                    "connect one with source_connect"
                ),
            )
        return src

    def _expand_families(self, expr: str, source: str, src: Source) -> str:
        """A name-template family written where a metric goes selects all its members and exposes
        the name-encoded text as the `dimension` label (bead 2as.26)."""
        if SLOT not in expr:
            return expr
        keeps = getattr(src, "flavor", "prometheus") == "victoriametrics"
        try:
            out, _ = rewrite_families(
                expr,
                lambda t: self.ws.families.info(source, t) is not None,
                keeps_names=keeps,
            )
        except FamilyQueryRefused as e:
            raise SourceError(str(e), hint="see the catalog family for the members") from e
        return out

    async def query(
        self,
        expr: str,
        start: str | None = None,
        end: str | None = None,
        step: str = "auto",
        source: str = "default",
        actor: Actor = "claude",
        allow_nonmergeable: bool = False,
        *,
        series_interval: tuple[int, dict | None] | None = None,
        purpose: dict | None = None,
    ) -> dict:
        """`series_interval`: (ms, provenance) to read at instead of the expression's own (a
        caller whose queries share one grid: check_littles_law's sub-steps and tiles).
        `purpose`: what an op fetched the dataset for, when not on the caller's request (e.g.
        {"role": "baseline_history", "for": <dataset>}: analyze's departure baseline, hczp); it
        labels the dataset.created event and the summary."""
        if not self._prewarmed and self.compute is not None:
            # a session that queries usually analyzes: one worker imports meanwhile (spec 2.2)
            self._prewarmed = True
            self.compute_pool.prewarm()  # type: ignore[union-attr]
        if is_code_expr(expr):
            raise SourceError(
                f"{expr.strip()} names a code output (fixed data), not a source query",
                hint="pass the output's dataset handle to show or the op instead of its expr",
            )
        start = start or self.get_default_range()
        end = end or "now"
        src = self._source(source)
        if language_of(src) == "es_dsl":
            return await self._query_es(src, source, expr, start, end, step, actor, purpose)
        await self.ensure_resolution(source)
        expr = self._expand_families(expr, source, src)
        now = self.clock()
        rng = TimeRange(parse_time(start, now), parse_time(end, now))
        # the series interval of this expression's metrics on a source whose jobs differ (iui2)
        res_ms, interval_basis = series_interval or await query_series_interval(src, expr, now)
        step_ms = auto_step(rng, res_ms) if step == "auto" else parse_duration(step)
        if step_ms <= 0:
            raise SourceError(
                f"step must be positive, got {step!r}",
                hint="use `auto` or a positive duration like 30s, 1m, 5m",
            )
        rng = _align_within_limit(rng, step_ms, "buckets")
        # A min/max envelope must see near-instant rates, so its window follows the series
        # interval; a window of one step averages a saturation spike away. A quantile is one
        # value per step, so it keeps the step-sized window.
        raw_expr = expr
        expr = expand(raw_expr, res_ms, res_ms)
        info = analyze(expr)
        if info.quantile is not None:
            expr = expand(raw_expr, step_ms, res_ms)
            info = analyze(expr)
        if info.problem:
            raise SourceError(info.problem, hint=QUANTILE_HINT)
        violations = nonmergeable_uses(
            expr, lambda m: self.ws.catalog_facts(src.name, m), override=allow_nonmergeable
        )
        if violations and not allow_nonmergeable:
            v = violations[0]
            raise SourceError(
                f"{v.metric}: {v.reason}",
                hint="recompute from the merged histogram/raw data, or pass "
                "allow_nonmergeable=true to chart it anyway with a caveat",
            )
        nonmergeable_caveats = sorted({v.caveat for v in violations if v.caveat})  # override only
        representation, q, n_min = "bucket_agg", None, None
        histogram = None
        gaps: list[MemberGap] = []
        if info.quantile is None:
            # a finer subquery step than the source's has its own cache entries
            ident = src.identity + ("" if res_ms == src.resolution_ms else f"|res{res_ms}")
            result = await self.cache.get(
                ident, expr, rng, step_ms, lambda r: _fetch_at(src, expr, r, step_ms, res_ms)
            )
            # buckets with a value but no sample: a scrape that spilled into the next bucket
            # keeps the expression's own value; a gap's fill is dropped (uup)
            result = settle_unobserved(
                result, expr=expr, start_ms=rng.start_ms, end_ms=rng.end_ms, step_ms=step_ms,
                resolution_ms=res_ms, semantics_flags=_semantics_flags(src),
            )  # fmt: skip
            gaps = await self._member_gaps(src, expr, rng, step_ms, res_ms)
        else:
            qx = info.quantile
            representation, q = "quantile", qx.q
            if hs := histogram_source(expr):
                histogram = {"selector": hs.selector, "by": list(hs.by)}
            result = await self.cache.get(
                src.identity,
                f"values|{expr}",
                rng,
                step_ms,
                lambda r: src.fetch_values(expr, r, step_ms),
            )
            if qx.count_expr is not None:
                count_expr = qx.count_expr
                counts = await self.cache.get(
                    src.identity,
                    f"values|{count_expr}",
                    rng,
                    step_ms,
                    lambda r: src.fetch_values(count_expr, r, step_ms),
                )
                result = attach_counts(result, counts)
                n_min = min_samples(q) if q is not None else None
        meta = self.datasets.put(
            source=src.name,
            expr=expr,
            rng=rng,
            step_ms=step_ms,
            resolution_ms=res_ms,
            result=result,
            representation=representation,
            quantile=q,
            n_min=n_min,
            histogram=histogram,
            semantics_flags=_semantics_flags(src),
            member_gaps=[g.to_row() for g in gaps],
            series_interval=interval_basis,
        )
        summary = self._time_summary(meta, result, now)
        if summary.get("series_count") == 0:
            summary["empty_result"] = absence_note(src.name, expr, summary.get("range"))
        if nonmergeable_caveats:  # a short code for the vocabulary; the argument is the payload
            summary["caveats"].append(NONMERGEABLE_CAVEAT)
            summary["nonmergeable"] = {
                "uses": [f"{v.op}({v.metric})" for v in violations],
                "explanation": nonmergeable_caveats[0],
            }
        self.workspaces.note_source(source)  # only once the query succeeded
        self.log.append(
            actor, "dataset.created", meta.id,
            {"expr": expr, **({"purpose": purpose} if purpose else {})},
        )  # fmt: skip
        if purpose:
            summary["purpose"] = purpose
        return {"dataset": meta.id, "summary": summary}

    async def _member_gaps(
        self, src: Source, expr: str, rng: TimeRange, step_ms: int, res_ms: int
    ) -> list[MemberGap]:
        """Members of an aggregating `expr` that were silent while others reported. The presence
        query is a companion: when the source refuses it the aggregate is still served, with its
        generic member_coverage_unknown caveat standing in for the located one."""
        presence = presence_expr(expr) if SOURCE_AGGREGATED.search(expr) else None
        if presence is None:
            return []
        try:
            return member_gaps(await _fetch_at(src, presence, rng, step_ms, res_ms), step_ms)
        except SourceError:
            return []

    async def _query_es(
        self, src: Source, source: str, expr: str, start: str, end: str, step: str,
        actor: Actor, purpose: dict | None = None,
    ) -> dict:  # fmt: skip
        """An Elasticsearch/OpenSearch query: the native request body, no PromQL pipeline (no
        family or $__rate_interval expansion, no PromQL analyze, no mergeability checks, no
        settle_unobserved: query buckets are exact tiles with no lookback fill)."""
        q = EsQuery.parse(expr)  # an unsupported shape is a SourceError listing the forms
        if q.form == "histogram":
            raise SourceError(
                "a histogram aggregation is a distribution, not a time series",
                hint="use query_distribution(selector=<this expr>, source=...) for counts per "
                "value bucket",
            )
        now = self.clock()
        rng = TimeRange(parse_time(start, now), parse_time(end, now))
        step_ms = auto_step(rng, src.resolution_ms) if step == "auto" else parse_duration(step)
        if step_ms < src.resolution_ms:
            raise SourceError(
                f"step {format_duration(step_ms)} is finer than source {src.name!r} accepts "
                f"({format_duration(src.resolution_ms)})",
                hint=f"use step >= {format_duration(src.resolution_ms)} or auto",
            )
        rng = _align_within_limit(rng, step_ms, "buckets")
        caveats: list[str] = []
        representation, qv, n_min = "bucket_agg", None, None
        # No series cache: the cache splits a range into fixed 720-bucket chunks, each fetched as
        # its own Elasticsearch request, which (1) turns every chunk edge into a fake leading/
        # trailing edge for _interior's zero-fill rule (a real interior zero near a chunk
        # boundary would be dropped as if it were missing) and (2) multiplies search.max_buckets
        # pressure by the number of chunks regardless of the actual requested range/step. ES
        # buckets are exact tiles with no lookback to settle, so there is nothing a cache buys
        # here (query_distribution already fetches ES directly for the same reason).
        if q.form == "percentile":
            # a percentile is per query bucket, never rolled up; n is the adapter's value_count
            representation, qv = "quantile", q.q
            n_min = min_samples(q.q) if q.q is not None else None
            caveats.append("approximate_percentile")
            result = await src.fetch_values(expr, rng, step_ms)
        else:
            if q.form in ("rate", "field_rate"):
                caveats.append("zero_is_no_documents")
            result = await src.fetch(expr, rng, step_ms)
        meta = self.datasets.put(
            source=src.name, expr=expr, rng=rng, step_ms=step_ms,
            resolution_ms=src.resolution_ms, result=result, representation=representation,
            quantile=qv, n_min=n_min, semantics_flags=_semantics_flags(src), caveats=caveats,
            query_language="es_dsl",
        )  # fmt: skip
        summary = self._time_summary(meta, result, now)
        if summary.get("series_count") == 0:
            summary["empty_result"] = absence_note(src.name, expr, summary.get("range"))
        self.workspaces.note_source(source)  # only once the query succeeded
        self.log.append(
            actor, "dataset.created", meta.id,
            {"expr": expr, **({"purpose": purpose} if purpose else {})},
        )  # fmt: skip
        if purpose:
            summary["purpose"] = purpose
        return {"dataset": meta.id, "summary": summary}

    def get_default_range(self) -> str:
        """The `start` new panels default to when the caller doesn't say (bead aqk)."""
        return self.workspace.get_setting("default_range", "now-1h")

    def set_default_range(self, value: str) -> str:
        now = self.clock()
        if parse_time(value, now) >= now:  # parse_time raises ValueError if unparseable
            # every defaulted query ends at now: a start at or after it would fail end <= start
            raise ValueError(f"default range {value!r} must start before now (e.g. now-1h)")
        self.workspace.set_setting("default_range", value)
        return value

    def _time_summary(self, meta, result, now: int, bundle=None) -> dict:
        bundle = bundle or dataset_bundle(self.datasets, meta, result)
        # the summary judges coverage from the bundle's states (carried through filters);
        # where coverage is not tracked there is nothing to judge, not a fresh guess
        states = bundle.companions.get("bucket_state")
        summary = summarize(
            meta, result, now_ms=now, settle_ms=self.cache.settle_ms,
            states=STATE_SCHEMA.to_frame() if states is None else states,
        )  # fmt: skip
        if (
            meta.representation == "bucket_agg"
            and meta.query_language == "promql"
            and looks_like_histogram(meta.expr)
        ):
            summary["caveats"].append("histogram_as_lines")
        return summary

    async def query_distribution(
        self,
        selector: str,
        by: Sequence[str] = (),
        start: str = "now-1h",
        end: str = "now",
        step: str = "auto",
        source: str = "default",
        actor: Actor = "claude",
    ) -> dict:
        src = self._source(source)
        await self.ensure_resolution(source)
        now = self.clock()
        rng = TimeRange(parse_time(start, now), parse_time(end, now))
        es = language_of(src) == "es_dsl"
        # the selector's own series interval on a source whose jobs differ (iui2, 6jtf)
        res_ms, interval_basis = await query_series_interval(src, selector, now)
        # increase() needs two samples per window; document counts need none
        floor = res_ms if es else 2 * res_ms
        step_ms = (
            auto_step(rng, floor, DIST_TARGET_COLUMNS) if step == "auto" else parse_duration(step)
        )
        if step_ms < floor:
            raise SourceError(
                f"step {format_duration(step_ms)} is shorter than "
                + (f"the finest query step ({format_duration(floor)})" if es
                   else f"two series intervals ({format_duration(floor)})"),
                hint=f"use step >= {format_duration(floor)} or auto"
                + ("" if es else "; counts come from increase() per step"),
            )  # fmt: skip
        rng = _align_within_limit(rng, step_ms, "columns")
        dist = await src.fetch_histogram(selector, tuple(by), rng, step_ms)
        meta = self.datasets.put_distribution(
            source=src.name, rng=rng, step_ms=step_ms, resolution_ms=res_ms,
            dist=dist, histogram={"selector": selector.strip(), "by": list(by)}, n_min=DIST_N_MIN,
            query_language=language_of(src), series_interval=interval_basis,
        )  # fmt: skip
        summary = summarize_distribution(meta, dist, now_ms=now, settle_ms=self.cache.settle_ms)
        if summary["series_count"] == 0:
            summary["empty_result"] = absence_note(src.name, meta.expr, summary.get("range"))
        self.workspaces.note_source(source)  # only once the query succeeded
        self.log.append(actor, "dataset.created", meta.id, {"expr": meta.expr})
        return {"dataset": meta.id, "summary": summary}

    def _distribution_panel_data(self, panel: Panel, dataset_id: str, width_px: int) -> dict:
        meta, dist = self.datasets.get_distribution(dataset_id)
        caveats = summarize_distribution(
            meta, dist, now_ms=self.clock(), settle_ms=self.cache.settle_ms
        )["caveats"]
        labels = series_labels(dist.series)
        layer = panel.spec["layers"][0]
        if layer["mark"] in WINDOW_MARKS:
            return histogram_panel_data(panel, meta, dist, labels, caveats, width_px)
        return heatmap_panel_data(panel, meta, dist, labels, caveats, width_px)

    async def distribution_panel(
        self,
        panel_id: str,
        start_ms: int,
        end_ms: int,
        baseline: str = "previous",
        actor: Actor = "user",
    ) -> Panel:
        if end_ms <= start_ms:
            raise ValueError("selection end must be after its start")
        panel = self.workspace.get_panel(panel_id)
        meta = self.datasets.meta(panel.dataset_ids[0])
        if meta.representation != "distribution":
            refuse_requery(meta, "a distribution of the selection")
            if not meta.histogram:
                raise SourceError(
                    "no histogram behind this panel",
                    hint="distributions come from histograms: use query_distribution on the _bucket or native histogram metric",
                )
            src = self._source(meta.source)
            step = max(meta.step_ms, 2 * src.resolution_ms)
            out = await self.query_distribution(
                meta.histogram["selector"], meta.histogram["by"], start=str(meta.start_ms),
                end=str(meta.end_ms), step=format_duration(step), source=meta.source, actor=actor,
            )  # fmt: skip
            meta = self.datasets.meta(out["dataset"])
        windows = [Window(start_ms=start_ms, end_ms=end_ms, label="selection")]
        span = end_ms - start_ms
        if (
            baseline == "previous"
            and meta.histogram
            and start_ms - span < meta.start_ms - meta.step_ms
        ):
            # the dataset does not reach back far enough for the comparison that was asked for:
            # widen it to cover the previous window instead of silently dropping the baseline
            out = await self.query_distribution(
                meta.histogram["selector"], meta.histogram["by"], start=str(start_ms - span),
                end=str(meta.end_ms), step=format_duration(meta.step_ms), source=meta.source,
                actor=actor,
            )  # fmt: skip
            meta = self.datasets.meta(out["dataset"])
        if baseline == "previous" and start_ms - span >= meta.start_ms - meta.step_ms:
            windows.append(Window(start_ms=start_ms - span, end_ms=start_ms, label="previous"))
        a, b = iso(start_ms)[11:16], iso(end_ms)[11:16]
        question = f"How are values distributed between {a}Z and {b}Z" + (
            ", compared with the preceding time range?" if len(windows) > 1 else "?"
        )
        unit = (panel.spec.get("y") or {}).get("unit")
        return self.show(
            meta.id, question, actor=actor, unit=unit, mark="histogram", windows=windows
        ).panel

    def fraction_over(
        self,
        dataset_id: str,
        x: float,
        start: str | None = None,
        end: str | None = None,
        by_series: bool = False,
    ) -> dict:
        """P(X > x) over a window of a distribution dataset: exact at source bucket edges,
        else bounded by the bucket containing x (never interpolated), with a Wilson 95%
        interval for the sampling noise. Series are merged by summing counts (additive)
        unless `by_series`."""
        meta, dist = self.datasets.get_distribution(dataset_id)
        now = self.clock()
        w0 = meta.start_ms - meta.step_ms if start is None else parse_time(start, now)
        w1 = meta.end_ms if end is None else parse_time(end, now)
        if w1 <= w0:
            raise ValueError("window end must be after its start")
        rows = dist.rows
        cols = dist.columns
        labels = series_labels(dist.series)
        if not by_series:
            rows = rows.with_columns(pl.lit("all").alias("series_id"))
            cols = (  # one column per step: counts are additive across series
                cols.group_by("ts_ms")
                .agg(pl.col("n").sum())
                .with_columns(pl.lit("all").alias("series_id"))
            )
            labels = {"all": {}}
        hists = window_histogram(rows, cols, meta.step_ms, w0, w1)
        n_min = meta.n_min or 0
        out = []
        for sid, lb in labels.items():
            h = hists.get(sid)
            r = fraction_over(h["lo"], h["hi"], h["c"], x) if h else None
            if r is None:
                out.append({"labels": lb, "n": 0, "fraction": None, "caveats": ["no_data"]})
                continue
            lo_ci, hi_ci = wilson(r.above, r.n)[0], wilson(r.above + r.inside, r.n)[1]
            value = r.lo if r.exact else (r.lo + r.hi) / 2
            res = {
                "labels": lb,
                "window": [iso(h["start_ms"]), iso(h["end_ms"])],
                "steps": h["columns"],
                "n": _round_sig(r.n),
                "exact": r.exact,
                "fraction": _round_sig(r.lo) if r.exact else [_round_sig(r.lo), _round_sig(r.hi)],
                "count_over": _round_sig(r.above) if r.exact else [_round_sig(r.above), _round_sig(r.above + r.inside)],
                "ci95": [_round_sig(lo_ci), _round_sig(hi_ci)],
                "caveats": ["low_count"] if r.n < n_min else [],
                # ready for finding_create: the interval covers bucket bound and sampling noise
                "evidence": {
                    "kind": "statistic", "dataset": dataset_id, "name": "fraction_over",
                    "value": value, "interval": [lo_ci, hi_ci], "exact": False,
                    "method": "bucket counts + Wilson 95%",
                    "params": {"x": x, "n": r.n, "exact_at_edge": r.exact},
                },
            }  # fmt: skip
            if not r.exact and r.bucket is not None:
                res["inside_bucket"] = [_edge_text(r.bucket[0]), _edge_text(r.bucket[1])]
            out.append(res)
        return mark_statistics(
            {"dataset": dataset_id, "x": x, "compare": comparison(dist.scheme.lower_inclusive),
             "series": out},
            self.datasets, [dataset_id],
        )  # fmt: skip

    async def scan_metrics(
        self,
        source: str,
        metrics: list[str] | None = None,
        prefix: str | None = None,
        limit: int = DEFAULT_SCAN,
        window: str = "30m",
        refresh: bool = False,
        budget_s: float = SCAN_BUDGET_S,
        actor: Actor = "system",
    ) -> dict:
        """T1 sample statistics for a bounded set of catalogued metrics (bead 2as.6).

        Never "all metrics": explicit names, else a prefix (hot first), else this workspace's hot
        metrics; at most MAX_SCAN queries per call, a wall-clock budget, metrics scanned in the
        last day skipped, and a metric above the source's series cap skipped with the reason."""
        src = self._source(source)
        window_ms = parse_duration(window)
        if not MIN_SCAN_WINDOW_MS <= window_ms <= MAX_SCAN_WINDOW_MS:
            raise ValueError(
                f"window must be between {format_duration(MIN_SCAN_WINDOW_MS)} and "
                f"{format_duration(MAX_SCAN_WINDOW_MS)}: a short window only suggests behaviour; "
                "long-range shape is the operating profile's job"
            )
        limit = max(1, min(limit, MAX_SCAN))
        res = max(src.resolution_ms, 1)
        step_ms = -(-max(res, window_ms // SCAN_POINTS) // res) * res  # whole resolutions
        skipped: list[dict] = []
        if metrics:
            targets = []
            for m in dict.fromkeys(metrics):
                if self.ws.catalog.has_metric(source, m):
                    targets.append(m)
                else:
                    skipped.append(
                        {"metric": m, "reason": "not in the catalog; run source_learn first"}
                    )
        else:
            hot = self.ws.catalog_hot(source)
            if prefix:
                names = self.ws.catalog.names(source, prefix, limit * SCAN_CANDIDATES)
                targets = sorted(names, key=lambda n: (n not in hot, n))
            else:
                targets = sorted(hot)
        es = language_of(src) == "es_dsl"  # catalogued names are document fields, not series
        scanned: list[dict] = []
        failed: list[dict] = []
        t0 = time.monotonic()
        attempted, stopped, left = 0, None, 0
        for i, metric in enumerate(targets):
            if self._classic_base(source, metric):
                skipped.append(
                    {
                        "metric": metric,
                        "reason": "classic histogram base name: not a series; scan its "
                        f"{metric}_count or {metric}_sum (query_distribution for its buckets)",
                    }
                )
                continue
            if es and self._field_type(source, metric) == "histogram":
                skipped.append(
                    {
                        "metric": metric,
                        "reason": "histogram field: pre-aggregated buckets, no per-document "
                        "values to scan (query_distribution reads its buckets)",
                    }
                )
                continue
            prev = self.ws.samples.get(source, metric)
            if prev is not None and not refresh and self.clock() - prev.scanned_ms < SCAN_FRESH_MS:
                skipped.append(
                    {
                        "metric": metric,
                        "reason": "scanned within the last day (refresh=true to redo)",
                    }
                )
                continue
            if attempted >= limit:
                stopped, left = "limit", len(targets) - i
                break
            if time.monotonic() - t0 >= budget_s:
                stopped, left = "budget", len(targets) - i
                break
            attempted += 1
            try:
                out = await self.query(
                    _es_field_stats(metric) if es else metric,
                    start=f"now-{format_duration(window_ms)}",
                    end="now",
                    step=format_duration(step_ms),
                    source=source,
                    actor=actor,
                )
            except LimitExceeded as e:
                skipped.append({"metric": metric, "reason": str(e)})
                continue
            except (SourceError, ValueError) as e:
                failed.append({"metric": metric, "reason": str(e)})
                continue
            ds = out["dataset"]
            _, result = self.datasets.get(ds)
            stats = pool(_series_stats(result.buckets))
            vrange = characteristic_range(result.buckets["avg"].to_list())
            done = self.ws.record_scan(
                source,
                metric,
                stats,
                ds,
                window_ms,
                step_ms,
                actor,
                value_range=vrange,
                per_document=es,
            )
            scanned.append(
                {
                    "metric": metric,
                    "verdict": "n/a: document field, no counter/gauge test" if es else stats.verdict,
                    "series": stats.series,
                    "samples": stats.n, "increases": stats.increases, "resets": stats.resets,
                    "small_decreases": stats.small_decreases, "negatives": stats.negatives,
                    "range": (
                        {
                            "p1": vrange.lo, "p99": vrange.hi, "min": vrange.min,
                            "max": vrange.max, "p1_ci95": list(vrange.lo_ci),
                            "p99_ci95": list(vrange.hi_ci),
                        }
                        if vrange else None
                    ),
                    **done,
                }
            )  # fmt: skip
        return {
            "source": source, "window": format_duration(window_ms), "step": format_duration(step_ms),
            "scanned": scanned, "skipped": skipped, "failed": failed,
            "stopped": stopped, "remaining": left,
        }  # fmt: skip

    def _field_type(self, source: str, metric: str) -> str | None:
        """The type the source itself reported (an ES mapping), not the winning claim: a pack
        may call a plain numeric field such as event.duration a histogram by role."""
        claims = self.ws.catalog_entry(source, metric).claims.get("type", [])
        return next((c.value for c in claims if c.origin == "metadata"), None)

    def _classic_base(self, source: str, metric: str) -> bool:
        """X of a classic histogram (X_bucket/_sum/_count): catalogued, but no series is named X."""
        h = self.ws.catalog_entry(source, metric).fields.get("histogram_family")
        return h is not None and f"{metric}_bucket" in h.value

    async def panel_card(self, panel_id: str) -> dict:
        """The metric card for a panel (bead 2as.12): catalog claims with provenance for each
        catalogued metric in the expression, the operating profile and measurable data quality."""
        p = self.workspace.get_panel(panel_id)
        meta, result = self.datasets.get(p.dataset_ids[0])
        if meta.code_node:
            return self._code_card(meta, result)
        parts = selector_parts(meta.expr)
        names = sorted(metric_names(meta.expr), key=lambda n: (parts is None or n != parts[0], n))
        known = [n for n in names if self.ws.catalog.has_metric(meta.source, n)][:MAX_METRICS]
        metrics = [self.ws.metric_section(meta.source, name) for name in known]
        return {
            "source": meta.source,
            "metrics": metrics,
            "learned": bool(metrics),
            "profile": await self._card_profile(meta),
            "quality": await self._card_quality(meta, result, known[0] if known else None, parts),
        }

    def _code_card(self, meta: DatasetMeta, result: FetchResult) -> dict:
        """Card of a code output: no catalog metrics, profile or scrape interval to look up (its
        expression names an output, not metrics); what the dataset itself says."""
        why = "code output: fixed data, not scraped from a source"
        series = self.datasets.series_count(meta.id)
        return {
            "source": meta.source,
            "metrics": [],
            "learned": False,
            "produced_by": {**(meta.producer or {}), "parents": list(meta.parents)},
            "profile": {"available": False, "reason": f"{why}: no operating profile"},
            "quality": {
                "step_ms": meta.step_ms, "resolution_ms": meta.resolution_ms,
                "scrape_interval_ms": None, "scrape_interval_reason": why, "series": series,
                "gap_pct": gap_pct(result.buckets, meta.start_ms, meta.end_ms, meta.step_ms),
                "resets": {"measured": False, "reason": why},
                "cardinality": {"in_panel": series, "catalog": None},
            },
        }  # fmt: skip

    async def _card_profile(self, meta: DatasetMeta) -> dict:
        have = self.profiles.cached(meta.source, meta.expr)
        if have is not None:
            return profile_card(have)
        try:
            self.profiles.target(meta.source, meta.expr)
        except SourceError as e:
            return {"available": False, "reason": str(e)}
        self.profiles.request(meta.source, meta.expr)  # compute in the background
        return {"available": False, "reason": "not computed yet (it is being computed now)"}

    def _card_resets(self, source: str, metric: str | None) -> dict:
        obs = self.ws.samples.get(source, metric) if metric else None
        if obs is None:
            return {
                "measured": False,
                "reason": "not scanned yet (catalog_scan measures it over a short window)",
            }
        return {
            "measured": True, "window_ms": obs.window_ms, "series": obs.series, "samples": obs.n,
            "resets": obs.resets, "small_decreases": obs.small_decreases, "negatives": obs.negatives,
            "verdict": obs.verdict, "scanned_ms": obs.scanned_ms,
        }  # fmt: skip

    async def _card_quality(self, meta, result, metric: str | None, parts) -> dict:
        interval, why = None, None
        selector = meta.expr if parts is not None else metric
        if selector is None:
            why = "the expression is not a single metric"
        else:
            hit = self._scrape_cache.get((meta.source, selector))
            if hit is not None and self.clock() - hit[0] < SCRAPE_CACHE_MS:
                interval, why = hit[1], hit[2]
            else:
                try:
                    interval = await self._source(meta.source).scrape_interval(selector)
                    why = None if interval else "fewer than 3 recent samples"
                except SourceError as e:
                    why = str(e)
                self._scrape_cache[(meta.source, selector)] = (self.clock(), interval, why)
        series = self.datasets.series_count(meta.id)
        return {
            "step_ms": meta.step_ms,
            "resolution_ms": meta.resolution_ms,
            "scrape_interval_ms": interval,
            "scrape_interval_reason": why,
            "series": series,
            "gap_pct": gap_pct(result.buckets, meta.start_ms, meta.end_ms, meta.step_ms),
            "resets": self._card_resets(meta.source, metric),
            "cardinality": {"in_panel": series, "catalog": None},
        }

    async def show_auto(
        self,
        dataset_id: str,
        question: str,
        actor: Actor = "claude",
        raw: bool = False,
        **kw,
    ) -> ShowResult:
        """`show`, choosing the form of the signal from the catalog (bead 2as.14).

        A plain selector of a counter is a running total: draw its rate instead, from a new dataset
        over the same window and step, and say so on the panel. `raw=True` draws what was asked."""
        meta = self.datasets.meta(dataset_id)
        auto_ok = (
            not raw
            and kw.get("mark", "auto") == "auto"
            and not meta.derived
            and meta.representation == "bucket_agg"
            and meta.code_node is None  # fixed data: drawn as produced, never re-queried
            and meta.query_language == "promql"
            and selector_parts(meta.expr) is not None
        )
        if auto_ok:
            metric = selector_parts(meta.expr)[0]  # type: ignore[index]
            if self.ws.catalog_facts(meta.source, metric).type == "counter":
                try:
                    rate = (
                        await self.query(
                            f"rate({meta.expr.strip()}[{RATE_INTERVAL}])",
                            start=str(meta.start_ms),
                            end=str(meta.end_ms),
                            step=format_duration(meta.step_ms),
                            source=meta.source,
                            actor=actor,
                        )
                    )["dataset"]
                except (SourceError, ValueError):
                    pass  # falls through to the raw chart, with the raw_counter warning
                else:
                    form = AutoForm(
                        transform="rate",
                        source_dataset=dataset_id,
                        reason=f"{metric} is a counter (a running total); its per-second rate is drawn",
                    )
                    return self.show(rate, question, actor, auto=form, **kw)
        return self.show(dataset_id, question, actor, raw_ok=raw, **kw)

    def plot_inline(
        self,
        question: str,
        series: list[dict],
        unit: str | None = None,
        actor: Actor = "claude",
        kind: str = "line",
        asserted: AssertedFacts = NOTHING_ASSERTED,
    ) -> ShowResult:
        """Draw series the caller supplied (no source query) as a panel in the workspace.

        Stored as fixed data (see core.inline_series), so the panel is an ordinary line panel
        that nothing re-fetches. Raises ValueError for malformed series and PlotTableError
        (refused_form) for a form the style guide forbids."""
        check_kind(kind)
        return self._show_inline(
            question, parse_inline_series(series, self.clock()), unit, actor, asserted=asserted
        )

    def plot_table(
        self,
        question: str,
        data: dict[str, list] | list[list],
        columns: list[str] | None = None,
        unit: str | None = None,
        actor: Actor = "claude",
        kind: str = "line",
        asserted: AssertedFacts = NOTHING_ASSERTED,
    ) -> ShowResult:
        """Draw labelled columns or a matrix the caller supplied as a line panel.

        The time axis is the column named ts, time or timestamp (else the first column), in epoch
        milliseconds; every other column is one line. `columns` names a matrix's columns.
        Raises PlotTableError (a ValueError) naming the reason the data was refused."""
        check_kind(kind)
        if isinstance(data, dict):
            table = parse_plot_columns(data, time_column=True)
        else:
            table = parse_plot_matrix(data, columns=columns, time_column=True)
        return self._show_inline(
            question, csv_inline_series(with_time_axis(table)), unit, actor, asserted=asserted
        )

    def import_table(
        self,
        name: str,
        *,
        path: str | None = None,
        csv: str | None = None,
        time_column: str | None = None,
        delimiter: str | None = None,
        description: str | None = None,
        actor: Actor = "claude",
    ) -> dict:
        """Import one file (or CSV text) as a table dataset (core.tables); returns its summary.
        The same name and content (sha256) imported again returns the stored dataset. Raises
        TableImportError naming the reason."""
        try:
            fmt_check_name(name)
        except ValueError as e:
            raise TableImportError(f"bad_name: {e}") from e
        got = read_import(path=path, csv=csv, time_column=time_column, delimiter=delimiter)
        sha = got.origin["sha256"]
        same_name = [
            m for m in self.datasets.list_metas()
            if m.representation == TABLE and m.code_node is None
            and (m.table or {}).get("name") == name
        ]  # fmt: skip
        reused = next(
            (
                m for m in same_name
                if (m.table or {}).get("origin", {}).get("sha256") == sha
                and (m.table or {}).get("time_column") == time_column
            ),
            None,
        )  # fmt: skip
        meta = reused or self.datasets.put_table(
            source=TABLE_SOURCE,
            expr=f"table:{name}",
            table=got.table,
            info={
                "name": name,
                "key": [],
                "intervals": {},
                "exact": [],
                "time_column": time_column,
                "origin": got.origin,
            },
            lineage=Lineage(
                producer={
                    "kind": "import",
                    "description": description
                    or f"imported from {got.origin.get('resolved', 'CSV text')}",
                },
                caveats=tuple(got.caveats),
            ),
            start_ms=got.start_ms,
            end_ms=got.end_ms,
        )
        self.log.append(
            actor, "dataset.created", meta.id,
            {"expr": meta.expr, "table": name, "sha256": sha, "rows": got.table.height,
             **({"reused": True} if reused else {})},
        )  # fmt: skip
        out = table_summary(meta)
        if reused:
            out["reused"] = True
        if others := [m.id for m in same_name if m.id != meta.id]:
            out["same_name"] = others  # other imports under this name (other content)
        return out

    def plot_csv(
        self,
        question: str,
        csv_text: str,
        unit: str | None = None,
        actor: Actor = "claude",
        kind: str = "line",
        asserted: AssertedFacts = NOTHING_ASSERTED,
    ) -> ShowResult:
        """Draw CSV text the caller supplied as a line panel: the same path as `plot_inline`.

        Raises PlotTableError (a ValueError) naming the reason the CSV was refused."""
        check_kind(kind)
        table = parse_plot_csv(csv_text, self.clock())
        return self._show_inline(question, csv_inline_series(table), unit, actor, asserted=asserted)

    def plot_metric_set(
        self,
        question: str,
        members: list[dict],
        actor: Actor = "claude",
    ) -> PanelGroup:
        """Draw related caller-supplied series as one panel group: one line panel per member on
        one shared time axis, window and crosshair (spec 6). Members keep their own y scale and
        unit and are never resampled; each role states its n, missing, step and coverage.

        Every member is validated before anything is drawn. Raises PlotTableError (a ValueError)
        naming the reason and the member that was refused."""
        parsed = parse_metric_set(members, self.clock())
        group = self.ws.group_create(
            actor, kind=METRIC_SET_KIND, key=question, source=INLINE_SOURCE, basis="supplied",
            start_ms=min(m.start_ms for m in parsed), end_ms=max(m.end_ms for m in parsed),
            step_ms=min(m.step_ms for m in parsed), roles=[],
            calendar_step=shared_calendar_label(parsed),
        )  # fmt: skip
        roles = [
            GroupRole(
                role=m.name,
                view="lines",
                members=len(m.series),
                notes=m.describe(),
                panel=self._show_inline(
                    question, m.series, m.unit, actor, GroupRef(id=group.id, role=m.name)
                ).panel.id,
            )
            for m in parsed
        ]
        notes = ["supplied by caller: not evidence about a system"]
        if len({(m.step_label, m.start_ms, m.end_ms) for m in parsed}) > 1:
            notes.append(
                "members differ in step or coverage: each is drawn at its own step on the shared "
                "time axis, nothing is resampled onto another member"
            )
        group = self.ws.objects.set_group(group.model_copy(update={"roles": roles, "notes": notes}))
        self.log.append(actor, "panel_group.updated", group.id, {"roles": len(roles)})
        return group

    def _show_inline(
        self,
        question: str,
        series: list[InlineSeries],
        unit: str | None,
        actor: Actor,
        group: GroupRef | None = None,
        asserted: AssertedFacts = NOTHING_ASSERTED,
    ) -> ShowResult:
        check_line_series_count(len(series))
        data = inline_data(series)
        meta = self.datasets.put(
            source=INLINE_SOURCE,
            expr=INLINE_EXPR,
            rng=TimeRange(data.start_ms, data.end_ms),
            step_ms=data.step_ms,
            resolution_ms=data.step_ms,
            calendar=data.calendar,
            result=data.result,
            lineage=_inline_lineage(INLINE_OUTPUT, actor),
        )
        self.log.append(actor, "dataset.created", meta.id, {"expr": INLINE_EXPR})
        return self.show(meta.id, question, actor, unit=unit, group=group, **asserted.show_kwargs())

    def stated_coverage(self, panel: Panel) -> list[str]:
        """Per series of a supplied line panel, by label, what the caller stated: "label: n=..,
        missing=..", missing being the panel's steps with no value (what its coverage rug marks)."""
        meta, result = self.datasets.get(panel.dataset_ids[0])
        names = {
            r["series_id"]: json.loads(r["labels"]).get("series", r["series_id"])
            for r in result.series.to_dicts()
        }
        n: dict[str, int] = {}
        slots: dict[str, int] = {}
        for r in supplied_states(meta, result).to_dicts():
            n[r["series_id"]] = n.get(r["series_id"], 0) + int(r["observed"])
            slots[r["series_id"]] = slots.get(r["series_id"], 0) + 1
        return [
            f"{names[sid]}: n={n[sid]}, missing={slots[sid] - n[sid]}"
            for sid in sorted(names, key=names.__getitem__)
        ]

    def plot_sample(
        self,
        question: str,
        table: PlotTable,
        unit: str | None = None,
        actor: Actor = "claude",
        mark: str = "histogram",
        row_labels: Sequence[str] | None = None,
        bar: BarSpec | None = None,
        drawn_from: str | None = None,
    ) -> ShowResult:
        """Draw the columns of `table` as a distribution of caller values: a windowless sample
        dataset (no time axis, nothing faked) that window marks draw column by column.

        Raises ChartRejected when `mark` cannot draw a sample or more than MAX_WINDOWS columns
        are compared. `row_labels` names a matrix's rows. Like any inline data it is fixed: refuse_requery refuses a re-scope."""
        meta = self.datasets.put_samples(
            source=INLINE_SOURCE,
            expr=SAMPLE_EXPR,
            columns={c.label: c.values for c in table.columns},
            lineage=_inline_lineage(SAMPLE_OUTPUT, actor, drawn_from),
            row_labels=row_labels,
        )
        self.log.append(actor, "dataset.created", meta.id, {"expr": SAMPLE_EXPR})
        return self.show(meta.id, question, actor, unit=unit, mark=mark, bar=bar)

    def plot_heatmap(
        self,
        question: str,
        data: dict[str, list] | list[list],
        columns: list[str] | None = None,
        labels: list[str] | None = None,
        unit: str | None = None,
        actor: Actor = "claude",
        drawn_from: str | None = None,
    ) -> ShowResult:
        """Draw a matrix (rows x columns, at most MAX_MATRIX_SIDE each way) the caller supplied
        as a heatmap with row and column labels and a legend stating the colour mapping.

        `labels` name the rows (default r0, r1, ...), `columns` a matrix's columns (default c0,
        c1, ...). Raises PlotTableError (a ValueError) naming the reason the data was refused."""
        if isinstance(data, dict):
            table = parse_plot_columns(data, labels, max_columns=MAX_MATRIX_SIDE)
        else:
            table = parse_plot_matrix(data, labels, columns, max_columns=MAX_MATRIX_SIDE)
        check_matrix_rows(table)
        return self.plot_sample(
            question, table, unit=unit, actor=actor, mark="heatmap", row_labels=table.row_labels,
            drawn_from=drawn_from,
        )  # fmt: skip

    def plot_bucket_heatmap(
        self,
        question: str,
        data: list[list],
        bounds: list[float | None],
        cumulative: bool = False,
        unit: str | None = None,
        actor: Actor = "claude",
    ) -> ShowResult:
        """Draw a series of histograms over time as a heatmap: time on x, the source's own bucket
        (`bounds`, upper edges, null = +Inf) on y, colour = count per interval.

        `data` is a matrix whose first column is epoch-millisecond time and whose other columns are
        the buckets in `bounds` order. `cumulative` says the buckets are Prometheus-classic
        counters (cumulative over le and over time): they are differenced, and a counter reset is a
        blank cell. Raises PlotTableError (a ValueError) naming the reason the data was refused."""
        table = with_time_axis(
            parse_plot_matrix(data, time_column=True, max_columns=MAX_MATRIX_SIDE)
        )
        columns, rows = bucket_heatmap_columns(table, bounds, cumulative)
        return self.plot_heatmap(question, columns, labels=rows, unit=unit, actor=actor)

    def plot_cumulative(
        self,
        question: str,
        data: dict[str, list] | list,
        kind: str,
        columns: list[str] | None = None,
        unit: str | None = None,
        actor: Actor = "claude",
        drawn_from: str | None = None,
    ) -> ShowResult:
        """Draw an array, labelled columns or a matrix the caller supplied as `kind` (one of
        SAMPLE_PLOT_KINDS), at most MAX_WINDOWS columns compared. A qq takes exactly two columns,
        of any lengths; each column's n and missing count are stated on the panel.

        Raises PlotTableError (a ValueError) naming the reason the data was refused."""
        if isinstance(data, dict):
            table = parse_plot_columns(data, max_columns=MAX_WINDOWS, unequal_lengths=True)
        elif all(isinstance(v, int | float | None) for v in data):
            table = parse_plot_array(data)
        else:
            table = parse_plot_matrix(data, columns=columns, max_columns=MAX_WINDOWS)
        check_cumulative_shape(kind, table)
        return self.plot_sample(
            question, table, unit=unit, actor=actor, mark=kind, drawn_from=drawn_from
        )

    def plot_bars(
        self,
        question: str,
        data: dict[str, list] | list,
        kind: str,
        labels: list[str] | None,
        unit: str | None = None,
        actor: Actor = "claude",
        scale: str = "linear",
        intervals: dict[str, list] | None = None,
        drawn_from: str | None = None,
    ) -> ShowResult:
        """Draw an array or labelled columns the caller supplied as bars named by `labels`.

        `kind` is "bar" (one column, at most MAX_BARS rows) or "bar_grouped" (2 to MAX_WINDOWS
        columns sharing the labels). A null value is drawn as "no value", never as zero.
        `scale` "ratio": the caller declares the values ratios, drawn from 1 on a log axis centred
        on 1; "linear" (default): amounts from zero. `intervals`: per column, [lo, hi] or null per
        row, drawn as whiskers. Raises PlotTableError (a ValueError) naming the reason the data was
        refused."""
        if isinstance(data, dict):
            table = parse_plot_columns(data, labels, max_columns=MAX_WINDOWS)
        else:
            table = parse_plot_array(data, labels)
        check_bar_shape(kind, table)
        whiskers = check_bar_values(table, scale, intervals)
        why = None if scale == "ratio" else ratio_suspicion(question, unit, table)
        bar = RATIO_BARS if scale == "ratio" else BarSpec(suspected_ratio=why is not None)
        bar = bar.model_copy(update={"intervals": whiskers})
        res = self.plot_sample(
            question, table, unit=unit, actor=actor, mark="bar", row_labels=table.row_labels,
            bar=bar, drawn_from=drawn_from,
        )  # fmt: skip
        if why is not None:  # t304: a ratio drawn as an amount; the panel carries the caveat
            res.issues.append(ValidationIssue(
                rule="ratio_on_zero_baseline", severity="warning", message=ratio_warning(why)
            ))  # fmt: skip
        return res

    async def show_binding(self, **kw) -> PanelGroup:
        """A bound USE / RED / Little's law metric set as one linked panel group (bead czt.3)."""
        await self.ensure_resolution(kw.get("source", "default"))
        return await self.bindings.show(**kw)

    async def binding_verdict(self, actor: Actor = "claude", **kw) -> dict:
        """Per-signal verdicts for a binding or panel group against reference windows (czt.4)."""
        self._need_model("binding_verdict")
        await self.ensure_resolution(kw.get("source") or "default")
        return await self.verdicts.verdict(actor=actor, **kw)

    async def reframe_group(
        self, group_id: str, start_ms: int, end_ms: int, actor: Actor = "user"
    ) -> PanelGroup:
        """The same panel group over another window (a selection): a NEW group, marked as
        reframed from this one, which stays as it was."""
        g = self.ws.group_get(group_id)
        return await self.bindings.show(
            source=g.source, kind=g.kind, key=g.key,
            suggestion=g.suggestion if g.basis == "suggestion" else None,
            start=str(start_ms), end=str(end_ms), matchers=g.matchers,
            error_matcher=g.error_matcher, actor=actor, reframed_from=g.id,
        )  # fmt: skip

    async def preview(
        self, panel_id: str, start: str, end: str, actor: Actor = "user", width_px: int = 800
    ) -> dict:
        """A dataset over a different range for `panel_id`, without touching it (bead aqk):
        the server side of a client-side zoom preview. Nothing is persisted or logged beyond
        the routine internal dataset.created event any fetch makes.

        Also returns enough to actually draw it (bead geje): a plain line-series payload for
        the new dataset, unattached to any panel. The caller renders it with its own "preview,
        not this panel's evidence" treatment; this is not the panel_data endpoint and carries
        none of a panel's caveats/overlays/rug/marginal."""
        p = self.workspace.get_panel(panel_id)
        meta = self.datasets.meta(p.dataset_ids[0])
        refuse_requery(meta, "a time-range preview")
        _refuse_derived_rescope(panel_id, meta, ChartSpec.model_validate(p.spec))
        # step=auto: the old step was chosen for the old range (a 15 m panel's step over 7 d
        # would be tens of thousands of buckets)
        out = await self.query(
            meta.expr, start=start, end=end, step="auto", source=meta.source, actor=actor
        )
        new_meta = self.datasets.meta(out["dataset"])
        out["start_ms"] = new_meta.start_ms
        out["end_ms"] = new_meta.end_ms
        if new_meta.representation != "distribution":
            series, effective_step_ms = self._preview_series(out["dataset"], width_px)
            out["series"] = series
            out["effective_step_ms"] = effective_step_ms
        return out

    def _preview_series(self, dataset_id: str, width_px: int) -> tuple[list[dict], int]:
        """Lightweight line-series payload for an unattached preview dataset: just enough to
        draw a chart at this width, none of panel_data's caveats/overlays/rug/filters."""
        meta, result = self.datasets.get(dataset_id)
        interval = self.datasets.interval(dataset_id)
        if meta.representation == "quantile" or interval is not None or meta.calendar:
            # never re-aggregate percentiles over time, nor a declared interval, nor calendar slots
            table, effective_step = result.buckets, meta.step_ms
        else:
            table, effective_step = lod(
                result.buckets,
                meta.step_ms,
                TimeRange(meta.start_ms, meta.end_ms),
                width_px,
                meta.merge_kind,
            )
        labels = series_labels(result.series)
        return series_payload(table, labels, interval), effective_step

    async def rescope(
        self, panel_id: str, start: str, end: str, actor: Actor = "user"
    ) -> ShowResult:
        """Accept a time-range change (bead aqk): a NEW panel over the new range, marked as
        rescoped from this one, which is left exactly as it was. Never applied silently."""
        p = self.workspace.get_panel(panel_id)
        spec = ChartSpec.model_validate(p.spec)
        mark = spec.layers[0].mark if spec.layers else "auto"
        if mark not in ("line+envelope", "fleet", "spc"):
            raise ValueError(
                f"rescope_unsupported_for_mark: {panel_id} is a {mark} panel; rescope only "
                "supports line+envelope, fleet and spc panels for now (hint: create a new "
                "panel over the new range instead)"
            )
        meta = self.datasets.meta(p.dataset_ids[0])
        refuse_requery(meta, "a time-range rescope")
        _refuse_derived_rescope(panel_id, meta, spec)
        layer = spec.layers[0]
        if mark == "spc" and not layer.windows and layer.spc is not None:
            # the baseline is a separately fetched reference (analyze_reference), not a window:
            # show() would silently auto-pick an in-dataset baseline for the new dataset
            raise ValueError(
                f"rescope_unsupported_for_spc_reference: {panel_id}'s spc baseline is a "
                "reference comparison, not an explicit window; rescope does not yet re-derive "
                "it (hint: create a new panel and re-run the reference comparison)"
            )
        # step=auto: the old step was chosen for the old range, not this one (reframe keeps the
        # window, so it keeps the step; a rescope changes the window)
        ds = (
            await self.query(
                meta.expr, start=start, end=end, step="auto", source=meta.source, actor=actor
            )
        )["dataset"]
        form = AutoForm(
            transform="rescope",
            source_dataset=p.dataset_ids[0],
            reason=f"rescoped from {panel_id}",
        )
        kwargs: dict = {}
        if spec.y.unit and (spec.y.unit_provenance or "").startswith("provided by"):
            kwargs["unit"] = spec.y.unit  # an asserted unit; an inferred one is re-inferred
        if (ab := spec.y.asserted_bounds) is not None:
            kwargs.update(bounds_lo=ab.lo, bounds_hi=ab.hi, bounds_by=ab.by)
        if (at := spec.y.asserted_type) is not None:
            kwargs["metric_type"] = at.type
        if spec.overlays.normal:
            kwargs["compute"] = ["normal"]  # the caller's opt-in carries over (t2e5.7)
        if mark == "fleet":
            # the panel's persisted config, not FleetOps' in-memory last call (lost on restart,
            # clobbered by any other fleet() on that dataset)
            cfg = layer.fleet or {}
            self.remote.fleet_summary(ds, **cfg)
            self.fleets.remember(ds, cfg.get("by"), cfg.get("scale", "auto"),
                                 cfg.get("normalise", "none"), cfg.get("band_window"))  # fmt: skip
            kwargs["mark"] = "fleet"
        elif mark == "spc":
            kwargs["mark"] = "spc"
            if layer.windows:
                w = layer.windows[0]
                kwargs["windows"] = [Window(start_ms=w.start_ms, end_ms=w.end_ms)]
        elif layer.quantiles:
            kwargs.update(mark="line+envelope", quantiles=list(layer.quantiles))
        res = self.show(ds, p.question, actor, auto=form, raw_ok=True, **kwargs)
        if rerank := _reranked(panel_id, layer.top, res.panel.spec["layers"][0].get("top")):
            res.issues.append(rerank)
        self.log.append(actor, "panel.rescoped", res.panel.id, {"from": panel_id})
        await self.y_context(res.panel.id, actor)
        return res

    async def reframe(self, panel_id: str, index: int, actor: Actor = "user") -> ShowResult:
        """Accept a proposed reframing (bead 2as.15): a NEW panel over the same window and step,
        marked as reframed from this one, which is left exactly as it was. Never applied silently."""
        p = self.workspace.get_panel(panel_id)
        spec = ChartSpec.model_validate(p.spec)
        options = spec.y.context.reframes if spec.y.context else []
        if not 0 <= index < len(options):
            raise ValueError(
                f"panel {panel_id} has {len(options)} reframings; index {index} is out of range"
            )
        choice = options[index]
        meta = self.datasets.meta(p.dataset_ids[0])
        refuse_requery(meta, "a reframing")
        ds = (
            await self.query(
                choice.expr,
                start=str(meta.start_ms),
                end=str(meta.end_ms),
                step=format_duration(meta.step_ms),
                source=meta.source,
                actor=actor,
            )
        )["dataset"]
        form = AutoForm(
            transform="reframe",
            source_dataset=p.dataset_ids[0],
            reason=f"reframed from {panel_id}: {choice.title}. {choice.reason}",
        )
        res = self.show(
            ds, f"{p.question} ({choice.title})", actor, unit=choice.unit, auto=form, raw_ok=True
        )
        await self.y_context(res.panel.id, actor)
        return res

    async def y_context(self, panel_id: str, actor: Actor = "system") -> YContext | None:
        """Work out what the catalog says about a time panel's y axis and record it (bead 2as.10).

        Natural bounds come from the metric's catalog `bounds` claim; the physical limit is the
        `bounded_by` metric fetched under the same label matchers. Only plain selectors (and
        rate/increase of one counter) qualify: bounds of a mixed expression belong to no single
        metric. A source failure degrades to a note: the panel still renders."""
        p = self.workspace.get_panel(panel_id)
        spec = ChartSpec.model_validate(p.spec)
        marks = {layer.mark for layer in spec.layers}
        fleet = marks == {"fleet"}
        if not (fleet or marks == {"line+envelope"}) or spec.signal:
            return None
        meta = self.datasets.meta(p.dataset_ids[0])
        if meta.code_node:
            return None  # no catalog metric, limit or profile behind a code output
        ctx = YContext()
        parts = selector_parts(meta.expr)
        metric = parts[0] if parts else counter_rate_metric(meta.expr)
        unit: tuple[str, str] | None = None  # a unit the bounds rule implies (never over Claude's)
        derived = None if parts else self._derived_bounds(meta)
        if spec.y.asserted_bounds is not None:
            ab = spec.y.asserted_bounds
            ctx.natural_lo, ctx.natural_hi = ab.lo, ab.hi
            ctx.bounds = _bounds_text(ab.lo, ab.hi)
            ctx.bounds_origin, ctx.bounds_basis = ab.by, f"asserted by {ab.by}"
        elif metric is not None and parts is not None:
            if found := self.ws.catalog_bounds(meta.source, metric):
                ctx.bounds, ctx.bounds_origin = found
                ctx.natural_lo, ctx.natural_hi = natural_range(found[0])
        elif derived is not None:
            ctx.natural_lo, ctx.natural_hi, ctx.bounds = derived.lo, derived.hi, derived.bounds
            ctx.bounds_origin, ctx.bounds_basis = "rule", derived.basis
            ctx.bounds_confidence = derived.confidence
            unit = (derived.unit, f"rule: {derived.basis}")
        elif metric is not None and self.ws.catalog_facts(meta.source, metric).type == "counter":
            # a rate of a counter is never negative, whatever the counter's own bounds say
            ctx.natural_lo, ctx.bounds, ctx.bounds_origin = 0.0, "≥0", "counter rate"
        if ctx.bounds is None and metric is None:
            ctx.notes.append("natural_bounds_unknown: the expression is not a single metric")
        if parts is not None:
            ctx.typical = self._typical_range(meta.source, parts[0])
        if fleet:
            # the spread band shares the members' value axis: bounds apply (unless the fleet is
            # normalised to each member's median, or log-scaled); limits and profiles are per series
            cfg = spec.layers[0].fleet or {}
            if cfg.get("normalise") == "member" and ctx.bounds is not None:
                ctx = YContext(notes=["natural_bounds_unknown: the fleet is normalised per member"])
                unit = None
            self.ws.set_y_context(p.id, ctx, actor, unit=unit)
            return ctx
        normal_opted = spec.overlays.normal  # `spec` is reused for context specs below
        specs = self.ws.catalog_context_specs(meta.source, metric) if metric else []
        level = parts is not None  # a plain selector; otherwise a rate of a counter (or nothing)
        rate_parts = counter_rate_parts(meta.expr)
        panel_matchers = (parts or rate_parts or ("", ""))[1]
        for spec in specs:
            applies = spec.params.get("applies_to", "level")
            if metric is not None and applies == "rate" and level:
                continue  # a bound on the rate says nothing about the running total
            if applies == "level" and not level:
                if spec.kind == "limit":
                    ctx.notes.append(
                        "limit_unavailable: the physical limit bounds the metric itself, not its rate"
                    )
                continue
            if line := await self._fetch_context_line(meta, panel_matchers, spec, ctx.notes):
                ctx.lines.append(line)
        if metric is not None:
            self.ws.raise_context_gaps(meta.source, metric, "system")
            ctx.reframes = self._reframes(meta, metric, panel_matchers, specs, ctx.lines)
        if normal_opted:  # the profile is a compute feature: only on opt-in (t2e5.7)
            if self.compute is None:
                ctx.notes.append("profile_unavailable: no compute server attached")
            else:
                ctx.profile = await self._fetch_profile(meta, ctx.notes)
        self.ws.set_y_context(p.id, ctx, actor, unit=unit)
        return ctx

    def _typical_range(self, source: str, metric: str) -> YTypical | None:
        """The catalog's observed range of a metric's values (4f1), for a y view: descriptive,
        labelled with its window and sample count, never treated as a bound."""
        e = (
            self.ws.catalog_entry(source, metric)
            if self.ws.catalog.has_metric(source, metric)
            else None
        )
        r = e.fields.get("typical_range") if e is not None else None
        if r is None or not isinstance(r.value, dict):
            return None
        v = r.value
        q = v.get("q") or [0.01, 0.99]
        basis = (
            f"p{q[0] * 100:g}–p{q[1] * 100:g} of {v['n']} samples ({v.get('series', '?')} series) "
            f"over a {v['window']} scan on {iso(r.ts_ms)[:10]}; observed, not a bound"
        )
        return YTypical(lo=float(v["lo"]), hi=float(v["hi"]), basis=basis)

    def _derived_bounds(self, meta: DatasetMeta):
        """Bounds the rule library carries for a derived expression, from catalog facts."""
        src = meta.source

        def nonneg(m: str) -> bool:
            if self.ws.catalog_facts(src, m).type == "counter":
                return True
            b = self.ws.catalog_bounds(src, m)
            return b is not None and natural_range(b[0])[0] == 0.0

        return derive_bounds(
            meta.expr,
            bounds_of=lambda m: (self.ws.catalog_bounds(src, m) or (None,))[0],
            nonneg=nonneg,
            unit_of=lambda m: self.ws.catalog_facts(src, m).unit,
            bounded_by=lambda a, b: b in self.ws.catalog_bounded_by(src, a),
        )

    async def _fetch_profile(self, meta: DatasetMeta, notes: list[str]) -> YProfile | None:
        """The operating range of what the panel shows, if it is (or soon will be) known.

        The first view computes the profile (a long-window query): wait briefly, then let the
        computation finish in the background and tell the panel to look again."""
        try:
            prof = await asyncio.wait_for(
                self.profiles.ensure(meta.source, meta.expr), PROFILE_WAIT_S
            )
        except TimeoutError:
            notes.append("profile_pending: the operating profile is still being computed")
            return None
        except (SourceError, ValueError) as e:
            notes.append(f"profile_unavailable: {e}")
            return None
        r = prof.pooled
        lo, hi = (r.envelope_lo, r.envelope_hi) if prof.extremes else (r.p005, r.p995)
        if lo is None or hi is None or not lo < hi:
            notes.append("profile_unavailable: the profile has no usable range")
            return None
        return YProfile(lo=lo, hi=hi, label=f"normal range ({format_duration(prof.window_ms)})")

    async def _fetch_context_line(
        self, meta: DatasetMeta, panel_matchers: str, spec: ContextSpec, notes: list[str]
    ) -> YLimit | None:
        """One context line for a panel: a constant, or the target metric fetched under the
        panel's own labels over its window and step. A source failure is a note, not an error."""
        common: dict[str, Any] = {
            "metric": spec.target, "basis": spec.basis, "kind": spec.kind, "label": spec.label,
            "origin": spec.origin, "confidence": spec.confidence, "tone": spec.tone,
        }  # fmt: skip
        if spec.value is not None:
            return YLimit(hi=spec.value, value=spec.value, **common)
        note = "limit_unavailable" if spec.kind == "limit" else "context_unavailable"
        expr = line_expr(spec.target, spec.params, panel_matchers)
        try:
            ds = (
                await self.query(
                    expr,
                    start=str(meta.start_ms),
                    end=str(meta.end_ms),
                    step=format_duration(meta.step_ms),
                    source=meta.source,
                    actor="system",
                )
            )["dataset"]
            m, result = self.datasets.get(ds)
            hi = value_stats(result.buckets, m.representation, m.n_min).hi
        except (SourceError, ValueError) as e:
            notes.append(f"{note}: {spec.target} could not be fetched ({e})")
            return None
        if hi is not None and hi <= 0 and spec.params.get("zero_is_unlimited"):
            notes.append(
                f"{note}: {spec.target} is 0 here, which means unlimited, so no line is drawn"
            )
            return None
        if hi is None:
            notes.append(f"{note}: {spec.target} has no data under these labels")
            return None
        return YLimit(dataset=ds, hi=hi, **common)

    def _reframes(
        self,
        meta: DatasetMeta,
        metric: str,
        panel_matchers: str,
        specs: list[ContextSpec],
        lines: list[YLimit],
    ) -> list[YReframe]:
        """Ways to show the metric that carry their own context: pack substitutions, and
        used-as-a-fraction-of-its-limit where a hard limit was found for this panel."""
        out = []
        for rule in self.ws.catalog_reframes(meta.source, metric):
            if (expr := swap_metric(meta.expr.strip(), rule.metric, rule.replace_with)) is not None:
                out.append(
                    YReframe(
                        title=rule.title, reason=rule.reason, basis=rule.basis, expr=expr,
                        kind="substitute",
                    )
                )  # fmt: skip
        drawn = {(ln.metric, ln.kind) for ln in lines}
        for spec in specs:
            if (
                spec.kind != "limit"
                or spec.value is not None
                or (spec.target, "limit") not in drawn
            ):
                continue
            bound = line_expr(spec.target, spec.params, panel_matchers)
            out.append(
                YReframe(
                    title=f"show as % of {spec.label or spec.target}",
                    reason="used as a fraction of its limit needs no second axis to be read",
                    basis=f"{spec.origin} {spec.kind}: {spec.target}",
                    expr=percent_of_limit(meta.expr.strip(), bound, spec.params.get("join_on")),
                    kind="percent_of_limit",
                    unit="%",
                )
            )
            out.append(
                YReframe(
                    title=f"show headroom to {spec.label or spec.target}",
                    reason="what is left carries the limit with it: no second line to compare against",
                    basis=f"{spec.origin} {spec.kind}: {spec.target}",
                    expr=headroom(meta.expr.strip(), bound, spec.params.get("join_on")),
                    kind="headroom",
                )
            )
            break  # the strongest limit only
        return out

    async def split_outcome(self, dataset_id: str, actor: Actor = "user") -> dict:
        """Latency by outcome (bead 2as.19): the same histogram for successful and for failed
        requests as two new panels, so fast errors cannot flatter the latency and slow ones cannot
        hide in it. The outcome label and its values are found and classified deterministically
        (analysis/outcome.py); values it cannot classify (4xx, unknown words) are left out and
        reported. The original is untouched."""
        meta = self.datasets.meta(dataset_id)
        refuse_requery(meta, "split_outcome (the histogram by outcome label)")
        h = meta.histogram
        if not h:
            raise ValueError(
                "splitting by outcome needs a histogram-backed dataset (a latency distribution or "
                "a histogram_quantile series)"
            )
        src = self._source(meta.source)
        cands = candidate_labels((await src.discover()).label_names)
        if not cands:
            raise ValueError(
                "this source has no outcome-like label "
                f"({', '.join(OUTCOME_LABELS[:4])}, ...); nothing to split by"
            )
        dstep = max(meta.step_ms, 2 * src.resolution_ms)
        rng = TimeRange(meta.start_ms, meta.end_ms)
        found = None
        for label in cands:
            dist = await src.fetch_histogram(h["selector"], (label,), rng, dstep)
            if dist.failed:  # the values seen may be missing some: no definitive classification
                raise SourceUnavailable(
                    f"the outcome-label probe on `{label}` got only a partial response "
                    f"({dist.failed[0][2]}); its values cannot be classified reliably",
                    hint="retry shortly",
                )
            values = [lb[label] for lb in series_labels(dist.series).values() if lb.get(label)]
            outcomes = classify(label, values)
            if outcomes.success or outcomes.failure:
                found = outcomes
                break
        if found is None:
            raise ValueError(
                f"none of the outcome labels {cands} has classifiable values on this histogram"
            )
        out: dict = {"label": found.label, "excluded": list(found.excluded), "dataset": dataset_id}
        for kind, values in (("success", found.success), ("failure", found.failure)):
            if not values:
                out[kind] = None
                continue
            sel = add_matcher(h["selector"], found.label, values)
            what = "successful" if kind == "success" else "failed"
            question = f"How long do {what} requests take ({found.label}=~{'|'.join(values)})?"
            if meta.representation == "distribution":
                ds = (
                    await self.query_distribution(
                        sel, h["by"], start=str(meta.start_ms), end=str(meta.end_ms),
                        step=format_duration(meta.step_ms), source=meta.source, actor=actor,
                    )
                )["dataset"]  # fmt: skip
                res = self.show(ds, question, actor)
            else:
                expr = meta.expr.replace(h["selector"], sel)
                if expr == meta.expr:
                    raise ValueError("the histogram selector is not written out in the expression")
                ds = (
                    await self.query(
                        expr, start=str(meta.start_ms), end=str(meta.end_ms),
                        step=format_duration(meta.step_ms), source=meta.source, actor=actor,
                    )
                )["dataset"]  # fmt: skip
                res = self.show(ds, question, actor, raw_ok=True)
                await self.y_context(res.panel.id, actor)
            out[kind] = {"panel": res.panel.id, "dataset": ds, "values": list(values)}
        if out["failure"] is None:
            out["note"] = f"no failed requests ({found.label}) in this window: nothing to compare"
        return out

    async def ensure_reference(self, panel_id: str, mode: str, actor: Actor) -> Reference:
        p = self.workspace.get_panel(panel_id)
        spec = ChartSpec.model_validate(p.spec)
        if any(layer.mark != "line+envelope" for layer in spec.layers):
            raise ValueError(
                f"marginals and indexed views apply to time-series panels; {p.id} is not one"
            )
        if (ref := spec.references.get(mode)) is not None:
            return ref
        meta = self.datasets.meta(p.dataset_ids[0])
        refuse_requery(
            meta,
            "the operating profile" if mode == "profile" else f"a {mode} reference window",
            "give the code the reference window as an input and show both outputs, or use the "
            "indexed view with baseline=window",
        )  # fmt: skip
        if mode == "profile":
            return await self._profile_reference(meta, actor)
        rw = reference_window(meta.start_ms, meta.end_ms, meta.step_ms, mode)
        common = {"source": meta.source, "actor": actor}
        series = (
            await self.query(
                meta.expr,
                start=str(rw.start_ms),
                end=str(rw.end_ms),
                step=format_duration(meta.step_ms),
                **common,
            )
        )["dataset"]
        dist = dist_cur = None
        if meta.histogram:
            h, src = meta.histogram, self._source(meta.source)
            dstep = format_duration(max(meta.step_ms, 2 * src.resolution_ms))
            dist_cur = (
                await self.query_distribution(
                    h["selector"],
                    h["by"],
                    start=str(meta.start_ms),
                    end=str(meta.end_ms),
                    step=dstep,
                    **common,
                )
            )["dataset"]
            dist = (
                await self.query_distribution(
                    h["selector"],
                    h["by"],
                    start=str(rw.start_ms),
                    end=str(rw.end_ms),
                    step=dstep,
                    **common,
                )
            )["dataset"]
        return Reference(
            mode=mode,
            label=rw.label,
            start_ms=rw.start_ms,
            end_ms=rw.end_ms,  # type: ignore[arg-type]
            shift_ms=rw.shift_ms,
            series=series,
            dist=dist,
            dist_current=dist_cur,
        )

    async def _profile_reference(self, meta: DatasetMeta, actor: Actor) -> Reference:
        """The panel's normal: the operating profile's hourly values for the same series, in the
        same seasonal buckets the window covers (bead 2as.22). Refuses what it cannot compare
        like with like (percentiles, histograms, steps coarser than an hour)."""
        if meta.representation != "bucket_agg" or meta.histogram or meta.derived:
            raise ValueError(
                "a marginal against the profile compares hourly means of plain series; this panel "
                "shows percentiles, observations or a derived series: use reference=previous or week"
            )
        hourly_means(self.datasets.get(meta.id)[1].buckets, meta.step_ms)  # refuses a coarse step
        profile = await self.profiles.ensure(meta.source, meta.expr)
        result, label = self.remote.profile_reference(meta, profile)
        ds = self.datasets.put(
            source=meta.source,
            expr=profile.expr,
            rng=TimeRange(profile.start_ms, profile.end_ms),
            step_ms=profile.step_ms,
            resolution_ms=profile.step_ms,
            result=result,
            derived={"op": "profile_reference", "from": profile.id, "label": label},
            query_language=meta.query_language,
        )
        self.log.append(
            actor,
            "dataset.created",
            ds.id,
            {"expr": profile.expr, "derived": {"op": "profile_reference", "from": profile.id}},
        )
        return Reference(
            mode="profile",
            label=label,
            start_ms=profile.start_ms,
            end_ms=profile.end_ms,
            shift_ms=0,
            series=ds.id,
        )

    async def set_marginal(
        self, panel_id: str, reference: str | None, actor: Actor, reason: str | None = None
    ) -> dict:
        if reference is None:
            self.ws.set_marginal(panel_id, None, None, actor)
            return {"panel": panel_id, "marginal": None}
        self._need_compute("marginal", plain="leave the panel without a marginal")
        ref = await self.ensure_reference(panel_id, reference, actor)
        p = self.ws.set_marginal(
            panel_id, Marginal(reference=ref.mode, author=actor, reason=reason), ref, actor
        )  # type: ignore[arg-type]
        assert self.compute is not None  # _need_compute above
        m = self.compute.marginal(p, self.datasets.meta(p.dataset_ids[0]))
        assert m is not None
        now, prev = m["windows"]
        return {
            "panel": p.id,
            "basis": m["basis"],
            "what": m["what"],
            "reference": ref.label,
            "n": {"now": now["n"], "reference": prev["n"]},
            "datasets": [ref.series, ref.dist],
        }

    def spectrum(
        self,
        dataset_id: str,
        top: int = 3,
        min_period: str | None = None,
        max_period: str | None = None,
    ) -> dict:
        """Dominant periods with intervals and false-alarm probabilities (bead 4ok.7)."""
        self._need_model("spectrum")
        out = self.remote.spectrum_summary(
            dataset_id,
            top,
            parse_duration(min_period) if min_period else None,
            parse_duration(max_period) if max_period else None,
        )
        found = [
            (p["period_s"], *p["interval_s"])
            for s in out["series"]
            for p in s["peaks"]
            if p["significant"]
        ]
        if hint := seasonal_hint(dataset_id, found):
            out["suggest"] = hint
        return mark_statistics(out, self.datasets, [dataset_id])

    def analyze(
        self,
        dataset_id: str,
        baseline_start: str | None = None,
        baseline_end: str | None = None,
    ) -> dict:
        """Periodicity, stability, SPC against a stated baseline, shape -> verdict (lkn.1)."""
        self._need_model("analyze")
        now = self.clock()
        out = self.remote.diagnostics_summary(
            dataset_id,
            parse_time(baseline_start, now) if baseline_start else None,
            parse_time(baseline_end, now) if baseline_end else None,
            now_ms=now,
        )
        self.diagnostics.remember(dataset_id, None)
        return mark_statistics(self._analyze_hint(dataset_id, out), self.datasets, [dataset_id])

    async def analyze_reference(
        self,
        dataset_id: str,
        baseline: str,
        cycles: int = 1,
        tz: str = "UTC",
        actor: Actor = "claude",
    ) -> dict:
        """analyze with SPC limits from a separately fetched earlier window (lkn.5)."""
        self._need_model("analyze")
        refuse_requery(
            self.datasets.meta(dataset_id), f"analyze(baseline={baseline!r})",
            "analyze it with a window baseline inside its range, or give the code the earlier "
            "window as an input",
        )  # fmt: skip
        ref = await self.diagnostics.fetch_reference(dataset_id, baseline, cycles, tz, actor)
        if self.datasets.meta(dataset_id).query_language == "promql":
            for d in [dataset_id, *(r["dataset"] for r in ref["refs"])]:
                await self.diagnostics.fetch_sibling(d, actor)
                await self.diagnostics.fetch_ratio(d, actor)

        def run() -> dict:
            out = self.remote.diagnostics_summary(dataset_id, ref=ref, now_ms=self.clock())
            self.diagnostics.remember(dataset_id, ref)
            return self._analyze_hint(dataset_id, out)

        return await self._seasonal_centre(dataset_id, run(), run)

    async def analyze_profiled(
        self,
        dataset_id: str,
        baseline_start: str | None = None,
        baseline_end: str | None = None,
    ) -> dict:
        """analyze, computing the operating profile first when the SPC centre needs its
        seasonal shape and none is cached (telemetry-nerd-3af). A counter series born on its
        first event gets its live sibling fetched first (absence read as 0 where it reports)."""
        self._need_model("analyze")
        if self.datasets.meta(dataset_id).query_language == "promql":
            await self.diagnostics.fetch_sibling(dataset_id, "claude")
            await self.diagnostics.fetch_ratio(dataset_id, "claude")
        out = self.analyze(dataset_id, baseline_start, baseline_end)
        if (
            wants_history(out) and self.diagnostics.history_of(dataset_id) is None
            and await self.diagnostics.fetch_history(dataset_id, "claude") is not None
        ):  # fmt: skip
            # a departure from a sparse or zero baseline: the series' own earlier history is its
            # longer baseline and a spread clean of the judged steps (mfox, n5i0)
            out = self.analyze(dataset_id, baseline_start, baseline_end)
        return await self._seasonal_centre(
            dataset_id, out, lambda: self.analyze(dataset_id, baseline_start, baseline_end)
        )

    async def _seasonal_centre(self, dataset_id: str, out: dict, rerun: Callable[[], dict]) -> dict:
        """A baseline shorter than 2 days cannot fit a daily/weekly cycle itself; the SPC centre
        then needs the operating profile's seasonal shape. Without a cached profile, compute it
        (bounded wait; it keeps computing in the background) and re-run, and say what happened:
        never a silent flat centre. `seasonal_centre.status`: profile (used), computed_now (just
        computed and used), not_seasonal (the profile has no cycle to follow), pending, or
        unavailable (no profile can be computed: why)."""
        meta = self.datasets.meta(dataset_id)

        def uses_profile(o: dict) -> bool:
            return any(
                "profile" in str((s.get("spc") or {}).get("centre", {}).get("seasonal") or "")
                for s in o.get("series", [])
            )

        def flag(o: dict, status: str, reason: str, caveat: str | None = None) -> dict:
            o["seasonal_centre"] = {"status": status, "reason": reason}
            if caveat and caveat not in o.setdefault("caveats", []):
                o["caveats"].append(caveat)
            return o

        if uses_profile(out):
            return flag(out, "profile", "the operating profile's seasonal shape is the centre")
        if meta.code_node or meta.derived or self.profiles.cached(meta.source, meta.expr):
            return out  # no profile applies, or the cached one was already considered
        if _baseline_cover_ms(out.get("baseline") or {}) >= 2 * DAY_MS:
            return out  # the baseline fits a daily cycle itself
        try:
            self.profiles.target(meta.source, meta.expr)
            prof = await asyncio.wait_for(
                self.profiles.ensure(meta.source, meta.expr), PROFILE_WAIT_S
            )
        except TimeoutError:
            return flag(
                out, "pending",
                "the baseline spans < 2 days and the operating profile (its seasonal shape) is "
                "still being computed: the centre is flat for now; re-run analyze shortly",
                "seasonal_profile_pending",
            )  # fmt: skip
        except (SourceError, ValueError) as e:
            return flag(
                out, "unavailable",
                f"the baseline spans < 2 days and no operating profile can be computed ({e}): "
                "a daily/weekly cycle is not modelled in the centre",
                "seasonal_profile_unavailable",
            )  # fmt: skip
        new = rerun()
        history = format_duration(prof.window_ms)
        if uses_profile(new):
            return flag(
                new, "computed_now",
                f"the operating profile ({history}) was computed for this analysis; its "
                "seasonal shape is the centre",
            )  # fmt: skip
        return flag(
            new, "not_seasonal",
            f"the operating profile ({history}) models no daily/weekly cycle for these series "
            "(none found, or too little history to fit one): the centre is flat",
        )  # fmt: skip

    def _analyze_hint(self, dataset_id: str, out: dict) -> dict:
        found = [
            (p["period_s"], *p["interval_s"])
            for s in out["series"]
            for p in s.get("frequency", {}).get("periods", [])
        ]
        if hint := seasonal_hint(dataset_id, found):
            out["suggest"] = hint
        return out

    def filter(
        self,
        dataset_id: str,
        kind: str,
        period: str,
        reason: str,
        period_hi: str | None = None,
        actor: Actor = "claude",
    ) -> dict:
        """Derive a low-/high-/band-pass filtered dataset; cutoff is a period (bead 4ok.9)."""
        if kind not in ("lowpass", "highpass", "bandpass"):
            raise ValueError("kind must be lowpass, highpass or bandpass")
        self._need_compute("filter", plain="show the unfiltered dataset")
        spec = FilterSpec(
            kind,  # type: ignore[arg-type]
            parse_duration(period),
            parse_duration(period_hi) if period_hi else None,
        )
        meta, result, extra = self.remote.signal_filter(dataset_id, spec, reason)
        lineage = None
        if meta.code_node:
            # still the code's output (fixed data, its unit), now filtered: a declared interval
            # or exactness does not survive a filter, so its uncertainty is unknown (spec §5.3:
            # citable, flagged); the parent's own status is replaced, not stacked
            caveats = [c for c in meta.source_caveats if c not in UNCERTAINTY_STATUS]
            caveats.append(NO_UNCERTAINTY)
            lineage = Lineage(
                producer=dict(meta.producer or {}), parents=(meta.id,), unit=meta.unit,
                caveats=tuple(caveats),
            )  # fmt: skip
        new = self.datasets.put(
            source=meta.source,
            expr=meta.expr,
            rng=TimeRange(meta.start_ms, meta.end_ms),
            step_ms=meta.step_ms,
            resolution_ms=meta.resolution_ms,
            result=result,
            representation=meta.representation,
            quantile=meta.quantile,
            n_min=meta.n_min,
            histogram=meta.histogram,
            derived=extra["derived"],
            lineage=lineage,
            query_language=meta.query_language,
        )
        self.log.append(
            actor,
            "dataset.created",
            new.id,
            {
                "expr": meta.expr,
                "derived": {k: extra["derived"][k] for k in ("op", "from", "label")},
            },
        )
        return {"dataset": new.id, "summary": extra["summary"]}

    @staticmethod
    def _refuse_reserved(name: str) -> None:
        if name in RESERVED_NAMES:
            raise SourceError(
                f"source name {name!r} is reserved for the daemon's configured source",
                hint="choose another name, e.g. the host or Grafana datasource name",
            )

    @staticmethod
    async def _close(source: object) -> None:
        aclose = getattr(source, "aclose", None)
        if aclose is not None:
            await aclose()

    def check_connectable(self, name: str, *, replace: bool) -> None:
        self._refuse_reserved(name)
        if self.sources.spec(name) is not None and not replace:
            raise SourceError(
                f"source {name!r} already exists",
                hint="pass replace=true to reconfigure it, or choose another name",
            )

    async def source_connect(
        self, spec: SourceSpec, *, replace: bool = False, actor: Actor = "claude"
    ) -> dict:
        self.check_connectable(spec.name, replace=replace)
        if isinstance(spec.auth, OAuthRef):
            await self.ensure_oauth_login(spec.auth, spec.name, spec.url, actor)
        source = self.sources.build(spec)  # raises MissingSecret before any network call
        try:
            status = await source.probe()
        except BaseException:  # failed or cancelled: the built source must not leak
            await self._close(source)
            raise
        try:  # a concurrent connect may have taken the name while this one probed
            old = self.sources.add(spec, source, replace=replace)
        except BaseException:
            await self._close(source)
            raise
        if old is not None:
            await self._close(old)
        self._resolution_tried.pop(spec.name, None)
        res = await self.learn_resolution(spec.name)
        public = spec.public()
        self.log.append(actor, "source.connected", spec.name, {"source": public})
        out = {"source": public, "status": status}
        if res is not None:
            out["resolution"] = res
        return out

    async def ensure_oauth_login(
        self, oauth: OAuthRef, name: str, source_url: str, actor: Actor
    ) -> None:
        """No-op if a valid token already exists for (oauth, name, source_url). Otherwise
        drives login: interactive PKCE for authorization_code, a direct token POST for
        client_credentials — no browser, no listener, no login URL."""
        state = load_token(token_path(self.data_dir, name))
        if state is not None and state.issuer_key == issuer_key(oauth, source_url):
            return
        if oauth.flow == "client_credentials":
            provider = TokenProvider(oauth, name, source_url, self.data_dir)
            try:
                await provider.client_credentials_login()
            finally:
                await provider.aclose()
            return
        async with CallbackListener() as listener:
            login = oauth_login(oauth, name, source_url, self.data_dir, listener)
            url = login.url()
            self.log.append(actor, "source.oauth_login_url", name, {"url": url})
            try:  # best effort: a headless/SSH daemon falls back to the log entry/timeout hint
                webbrowser.open(url)
            except webbrowser.Error:
                pass
            await login.complete()

    def source_list(self) -> list[dict]:
        out = self.sources.describe()
        for entry in out:
            info = getattr(self.sources.get(entry["name"]), "resolution_info", None)
            if info is not None:
                entry["resolution"] = info()
        return out

    async def source_status(self, name: str) -> dict:
        source = self.sources.get(name)
        if source is None:
            raise SourceError(f"unknown source {name!r}", hint="see source_list for names")
        try:
            out = await source.probe()
        except SourceError as e:
            return {"reachable": False, "error": str(e), "hint": e.hint}
        if getattr(source, "resolution_origin", None) == "assumed":
            self._resolution_tried.pop(name, None)  # a status check is a good time to retry
        if (res := await self.learn_resolution(name, once=True)) is not None:
            out["resolution"] = res
        return out

    async def learn_resolution(self, name: str, once: bool = False) -> dict | None:
        """Measure the source's scrape spacing and use it as its resolution unless one is
        configured (bead wbw). once: skip when already learned or tried. None for sources that
        cannot measure it (replays, fakes). A failed probe leaves the resolution as it was."""
        src = self.sources.get(name)
        learn = getattr(src, "learn_resolution", None)
        if learn is None:
            return None
        if once and name in self._resolution_tried:
            return src.resolution_info()  # type: ignore[union-attr]
        self._resolution_tried[name] = self.clock()
        names = [n for n in self.ws.catalog.names(name, None, 5) if n != "up"]
        try:
            return await learn(names)
        except Exception as e:  # noqa: BLE001 - best effort: the resolution stays as it was
            _logger.info("resolution probe of %s failed: %r", name, e)
            return src.resolution_info()  # type: ignore[union-attr]

    async def learn_resolutions(self) -> None:
        """At daemon start: measure every live source whose resolution is not configured."""
        for name in list(self.sources):
            if getattr(self.sources.get(name), "resolution_origin", None) == "assumed":
                await self.learn_resolution(name)

    async def ensure_resolution(self, name: str) -> None:
        """Before a query: a source whose resolution is still assumed (nothing to measure when
        it was connected, e.g. a fresh VM) re-probes, at most once a minute."""
        src = self.sources.get(name)
        if getattr(src, "resolution_origin", None) != "assumed":
            return
        last = self._resolution_tried.get(name)
        if last is not None and self.clock() - last < RESOLUTION_RETRY_MS:
            return
        await self.learn_resolution(name)

    async def source_disconnect(self, name: str, actor: Actor = "claude") -> None:
        self._refuse_reserved(name)
        old = self.sources.remove(name)
        if old is not None:
            await self._close(old)
        token_path(self.data_dir, name).unlink(missing_ok=True)  # no-op for non-OAuth sources
        self.log.append(actor, "source.disconnected", name, {})

    async def learn(self, source: str = "default", actor: Actor = "system") -> dict:
        """Discover a source and (re-)learn its catalog from the result, and its resolution
        from the scrape spacing of its series (bead wbw)."""
        discovery = await self._source(source).discover()
        out = self.ws.catalog_learn(source, discovery, actor)
        if (res := await self.learn_resolution(source)) is not None:
            out = {**out, "resolution": res}
        return out

    def show(
        self,
        dataset_id: str,
        question: str,
        actor: Actor = "claude",
        unit: str | None = None,
        mark: str = "auto",
        windows: list[Window] | None = None,
        quantiles: list[float] | None = None,
        view: str | None = None,
        segment: str | None = None,
        overlap: float | None = None,
        auto: AutoForm | None = None,
        raw_ok: bool = False,
        bounds_lo: float | None = None,
        bounds_hi: float | None = None,
        bounds_by: str | None = None,
        group: GroupRef | None = None,
        metric_type: MetricType | None = None,
        bar: BarSpec | None = None,
        compute: str | list[str] | None = None,
    ) -> ShowResult:
        """Draw a dataset as a panel. `compute` opts the panel in to compute features
        (`panel_compute.SHOW_FEATURES`); without it the panel carries none (spec 4.3). An
        analysis mark or a filter output is itself the opt-in to its compute."""
        opted = show_features(compute)
        if opted:
            self._need_compute(*opted)
        asked_unit = unit
        meta = self.datasets.meta(dataset_id)
        refuse_estimate(self.datasets, meta)
        if mark in ANALYSIS_MARKS:
            self._need_compute("analysis", plain="show it with mark auto")
        elif meta.derived and mark == "auto":
            self._need_compute("filter", plain="show the unfiltered dataset")
        # An agent-provided unit (Claude learned it from the source, the emitting
        # tool, etc.) wins over suffix inference and records who vouched for it.
        # A code output's unit is what the code declared; its expr names no catalog metric.
        provenance = f"provided by {actor}" if unit else None
        unit_warning = None
        if unit and not meta.code_node:
            unit, provenance, unit_warning = self._verify_unit(meta, unit, provenance)
        if not unit and meta.code_node and meta.unit:
            unit, provenance = meta.unit, f"declared by code node {meta.code_node}"
        es = meta.query_language == "es_dsl"
        if not unit and es:
            unit, provenance = self._es_unit(meta)
        spec = auto_spec(
            dataset_id,
            expr=None if (meta.code_node or es) else meta.expr,
            unit=unit,
            unit_provenance=provenance,
            representation=meta.representation,
            lookup=lambda metric: self.ws.catalog_facts(meta.source, metric),
        )
        spec.auto = auto
        spec.group = group
        if bounds_lo is not None or bounds_hi is not None:
            # the caller vouches for natural bounds, like an asserted unit (bead f2z)
            spec.y.asserted_bounds = AssertedBounds(
                lo=bounds_lo, hi=bounds_hi, by=bounds_by or actor
            )
        if metric_type is not None:
            spec.y.asserted_type = AssertedMetricType(type=metric_type, by=actor)
        panel_datasets = [dataset_id]
        if mark in SPECTRAL_MARKS:
            self.signal.check(dataset_id, mark)
            layer = Layer(mark=mark, data=dataset_id)  # type: ignore[arg-type]
            if mark == "spectrogram":
                span = meta.end_ms - meta.start_ms + meta.step_ms
                seg = parse_duration(segment) if segment else _auto_segment(span, meta.step_ms)
                lo, hi = 16 * meta.step_ms, span // 4
                if not lo <= seg <= hi:
                    raise ValueError(
                        f"segment {format_duration(seg)} must lie between {format_duration(lo)} "
                        f"(16 steps) and {format_duration(hi)} (a quarter of the range)"
                    )
                layer.segment_ms, layer.overlap = seg, 0.5 if overlap is None else overlap
            spec.layers = [layer]
        elif mark == "spc":
            self.signal.check(dataset_id, "analyze")
            if len(windows or []) > 1:
                raise ValueError("spc takes at most one window: the baseline")
            w = (windows or [None])[0]
            if w is not None:
                resolve_baseline(meta, w.start_ms, w.end_ms)  # validates; the label is fixed
                w = Window(start_ms=w.start_ms, end_ms=w.end_ms, label="baseline")
            ref = None if w else self.diagnostics.last_reference(dataset_id)
            spec.layers = [Layer(mark="spc", data=dataset_id, windows=[w] if w else [], spc=ref)]
        elif mark == "seasonal":
            if SeasonalDistOps.applies(meta):  # latency: one histogram per cycle, no curve (9lv)
                raise ValueError(self.seasonal_dist.draw(dataset_id))
            cfg = self.seasonal.last_config(dataset_id)
            spec.layers = [Layer(mark="seasonal", data=dataset_id, seasonal=cfg)]
        elif mark == "littles":
            cfg = self.littles.last_config(dataset_id)
            spec.layers = [Layer(mark="littles", data=dataset_id, littles=cfg)]
            spec.y.unit = spec.y.unit or "requests"
            panel_datasets = list(dict.fromkeys([dataset_id, *cfg["datasets"].values()]))
        elif mark == "fleet":
            cfg = self.fleets.last_config(dataset_id)
            # validates (percentiles, units, members) now
            self.remote.panel_analysis(dataset_id, {"mark": "fleet", "fleet": cfg})
            spec.layers = [Layer(mark="fleet", data=dataset_id, fleet=cfg)]
        elif meta.representation == "samples":
            _, sample = self.datasets.get_samples(dataset_id)
            spec.layers = [Layer(
                mark="histogram" if mark == "auto" else mark,  # type: ignore[arg-type]
                data=dataset_id,
                columns=list(sample),
                bar=bar or BarSpec(),
            )]  # fmt: skip
        elif meta.derived and mark == "auto":
            d = meta.derived
            views = offered_views(d["op"])
            if view is not None and view not in views:
                raise ValueError(
                    f"view {view!r} is not offered for a {d['op']} ({', '.join(views)})"
                )
            spec.layers = [
                Layer(mark="line+envelope", data=dataset_id),
                Layer(mark="line+envelope", data=d["from"], role="context"),
            ]
            spec.signal = SignalViews(
                filter=d["label"], kind=d["op"], reason=d["reason"], offered=views,
                default=view or views[0],
            )  # type: ignore[arg-type]  # fmt: skip
            panel_datasets = [dataset_id, d["from"]]
        elif mark != "auto":
            for w in windows or []:
                if not meta.start_ms - meta.step_ms <= w.start_ms < w.end_ms <= meta.end_ms:
                    raise ValueError(
                        f"window {iso(w.start_ms)}..{iso(w.end_ms)} is outside the dataset range"
                    )
            layer = Layer(mark=mark, data=dataset_id, windows=windows or [])  # type: ignore[arg-type]
            if quantiles is not None:
                layer.quantiles = [float(q) for q in quantiles]
            spec.layers = [layer]
            if mark in WINDOW_MARKS:
                spec.view_questions = {mark: question.strip()}
        cut: list[ValidationIssue] = []
        if (
            mark in ("auto", "line+envelope")
            and len(spec.layers) == 1
            and spec.layers[0].mark == "line+envelope"
            and self.datasets.series_count(dataset_id) > LINE_SERIES_BUDGET
        ):
            cut = self._over_line_budget(dataset_id, meta, spec, mark)
        issues = validate(
            spec,
            {d: self.datasets.series_count(d) for d in panel_datasets},
            {d: self.datasets.meta(d).representation for d in panel_datasets},
        )
        issues += cut
        counters = (
            raw_counters(meta.expr, lambda m: self.ws.catalog_facts(meta.source, m))
            if spec.layers[0].mark == "line+envelope"
            and not meta.derived
            and not meta.code_node
            and not es
            else []
        )
        if counters and not (auto or raw_ok):
            issues.append(
                ValidationIssue(
                    rule="raw_counter",
                    severity="warning",
                    message=(
                        f"{', '.join(counters)} is a counter, so this draws a running total that "
                        "only grows; chart rate(...[$__rate_interval]) to see what happens"
                    ),
                )
            )
        if spec.y.asserted_bounds is not None and (
            spec.signal
            or any(layer.mark not in ("line+envelope", "fleet") for layer in spec.layers)
        ):
            spec.y.asserted_bounds = None
            issues.append(
                ValidationIssue(
                    rule="bounds_not_applied",
                    severity="warning",
                    message=(
                        "bounds_lo/bounds_hi were not stored: this panel has no plain value axis "
                        "(heatmap, histogram, spc, spectrum, filter views)"
                    ),
                )
            )
        if unit_warning:
            issues.append(
                ValidationIssue(rule="unit_unverified", severity="warning", message=unit_warning)
            )
        normal_ok = [layer.mark for layer in spec.layers] == ["line+envelope"] and not (
            spec.signal or meta.code_node
        )
        spec.overlays.normal = "normal" in opted and normal_ok
        if "normal" in opted and not normal_ok:
            issues.append(
                ValidationIssue(
                    rule="compute_not_applied",
                    severity="warning",
                    message=(
                        "compute 'normal' was not applied: the normal band is drawn on line "
                        "panels of a queried series only"
                    ),
                )
            )
        errors = [i for i in issues if i.severity == "error"]
        if errors:
            raise ChartRejected(errors)
        warnings = [i for i in issues if i.severity == "warning"]
        if spec.view_questions and group is None:
            same = self._same_distribution_panel(spec, explicit_unit=asked_unit is not None)
            if same is not None:
                return self._switch_distribution_view(same, spec, question, actor, warnings)
        with self.log.transaction():
            panel = self.workspace.create_panel(question, spec.model_dump(), panel_datasets)
            self.log.append(actor, "panel.created", panel.id, {"question": panel.question})
        if (
            self.auto_profile
            and spec.overlays.normal  # the profile is compute: only on opt-in (t2e5.7)
            and spec.layers[0].mark == "line+envelope"
            and not meta.derived
            and not meta.code_node
            and not es
        ):
            self.profiles.request(meta.source, meta.expr)  # lazy T1 profile on first view
        return ShowResult(panel, warnings)

    def _same_distribution_panel(self, spec: ChartSpec, explicit_unit: bool) -> Panel | None:
        """The newest open distribution panel of this workspace drawing the same dataset over the
        same time ranges as `spec` (histogram, ECDF, quantile, CCDF and Q-Q are toggles of one
        panel, so another mark is another view of it: bead ferf). A unit the caller gave that
        differs from the panel's is a different chart."""
        layer = spec.layers[0]
        want = [(w.start_ms, w.end_ms) for w in layer.windows]
        for p in self.workspace.list_panels():
            layers = p.spec.get("layers") or []
            if len(layers) != 1 or p.spec.get("group") or p.spec.get("signal"):
                continue
            have = layers[0]
            if have.get("mark") not in WINDOW_MARKS or have.get("data") != layer.data:
                continue
            if [(w["start_ms"], w["end_ms"]) for w in have.get("windows") or []] != want:
                continue
            if explicit_unit and (p.spec.get("y") or {}).get("unit") != spec.y.unit:
                continue
            return p
        return None

    def _switch_distribution_view(
        self,
        panel: Panel,
        spec: ChartSpec,
        question: str,
        actor: Actor,
        warnings: list[ValidationIssue],
    ) -> ShowResult:
        """Open `panel` on the view `spec` asks for and record `question` as that view's question
        (beads ferf, uqxp), instead of drawing a second panel identical but for the toggle."""
        if not question or not question.strip():
            raise ValueError("every panel must answer an explicit question")
        new = spec.layers[0]
        old = ChartSpec.model_validate(panel.spec)
        was = old.layers[0].mark
        if not old.view_questions:  # drawn before views carried questions
            old.view_questions = {was: panel.question}
        old.layers[0].mark = new.mark
        if new.quantiles is not None:
            old.layers[0].quantiles = new.quantiles
        old.view_questions = {**old.view_questions, new.mark: question.strip()}
        with self.log.transaction():
            panel = self.workspace.set_spec(panel.id, old.model_dump())
            self.log.append(
                actor,
                "panel.view_switched",
                panel.id,
                {"view": new.mark, "from": was, "question": question.strip()},
            )
        views = "histogram, ECDF, quantile, CCDF" + (" and Q-Q" if len(new.windows) == 2 else "")
        note = ValidationIssue(
            rule="reused_panel",
            severity="warning",
            message=(
                f"{panel.id} already draws this dataset over the same time ranges: it now opens "
                f"on {new.mark} with this question as that view's title, no second panel drawn "
                f"({views} are toggles of one panel; tell the user which toggle answers what)"
            ),
        )
        return ShowResult(panel, [*warnings, note], reused=True)

    def _type_caution(self, panel: Panel, meta: DatasetMeta) -> TypeCaution:
        """Whether a line panel's metric type is undetermined, so it is drawn under the cautious
        model (t2e5.6): the caller's asserted type, else the representation, the expression, or the
        catalog's (or name rules') facts. Elasticsearch forms fix their own type."""
        if meta.query_language == "es_dsl":
            return TypeCaution(False, "fixed by the Elasticsearch form")
        asserted = (panel.spec.get("y") or {}).get("asserted_type") or {}
        return type_caution(
            asserted_type=asserted.get("type"),
            representation=meta.representation,
            expr=None if meta.code_node else meta.expr,
            merge=meta.merge_kind,
            lookup=lambda m: self.ws.catalog_facts(meta.source, m),
        )

    def _es_unit(self, meta: DatasetMeta) -> tuple[str | None, str | None]:
        """The unit of an Elasticsearch dataset: the aggregated field's catalog unit for the
        stats, percentile and histogram forms; none for the rate forms (a document is not
        necessarily a request: the caller passes unit, e.g. req/s)."""
        q = EsQuery.parse(meta.expr)
        if q.form in ("rate", "field_rate", "in_flight") or q.field is None:
            return None, None  # in_flight: a number of requests; its field is the duration
        # the catalog's claims only: catalog_facts falls back to Prometheus name rules, which
        # must never be applied to a field path (spec: name-based inference is skipped)
        claims = self.ws.catalog.claims_for(meta.source, q.field)
        unit = facts_from_claims(claims).unit if claims else None
        return (unit, f"catalog unit of field {q.field}") if unit else (None, None)

    def _verify_unit(
        self, meta: DatasetMeta, unit: str, provenance: str | None
    ) -> tuple[str, str | None, str | None]:
        """An asserted y unit, checked against what the catalog (or a derived-bounds rule) says
        the expression returns and against the data range (telemetry-nerd-lei). A scale or
        dimension conflict is refused; an unverifiable unit is kept, flagged in its provenance."""
        if meta.query_language == "es_dsl":
            expected, why = self._es_unit(meta)
        elif meta.representation == "distribution":
            expected, why = None, None  # the unit labels the value axis of buckets, not a line
        else:
            derived = self._derived_bounds(meta)
            if derived is not None:
                expected, why = derived.unit, f"rule: {derived.basis}"
            elif has_division(meta.expr):
                # the token walk does not see operators: a quotient (bytes / bytes) would be
                # "inferred" in its operands' unit, so there is nothing sound to check against
                expected, why = None, None
            else:
                expected, why = infer_unit_with_provenance(
                    meta.expr, lambda m: self.ws.catalog_facts(meta.source, m)
                )
        check = check_unit(unit, expected, why, self._value_range(meta.id))
        if check.problem:
            raise ValueError(check.problem)
        if check.provenance_note:
            provenance = f"{provenance}; {check.provenance_note}"
        elif expected is None and not self.catalog_enabled:
            # no catalog to check against: say so rather than drop the check silently (t2e5.9)
            provenance = f"{provenance}; {UNCHECKED_NO_CATALOG}"
        return unit, provenance, check.warning

    def _value_range(self, dataset_id: str) -> tuple[float, float] | None:
        """Finite (min, max) over every series and step of a series dataset, else None."""
        try:
            _, result = self.datasets.get(dataset_id)
        except (NotFound, ValueError):
            return None
        b = result.buckets
        if b is None or b.height == 0 or "min" not in b.columns:
            return None
        lo = b["min"].min() if b.height else None
        hi = b["max"].max() if b.height else None
        if lo is None or hi is None or not (math.isfinite(lo) and math.isfinite(hi)):
            return None
        return float(lo), float(hi)

    async def operating_profile(
        self, expr: str, source: str = "default", refresh: bool = False
    ) -> dict:
        """T1 operating profile of what `expr` shows, computed now if missing or a day old."""
        self._need_model("operating_profile")
        p = await self.profiles.ensure(source, expr, force=refresh)
        return p.summary()

    def _overlays(
        self, panel, meta, series, labels, step_ms: int, width_px: int, normal_on: bool
    ) -> dict:
        """Normal band, limit line and last-week ghost: what each is, whether it is on, and its
        data when on. Disabled chips carry their reason (bead 2as.11). The normal band is a
        compute feature (t2e5.7): its data comes through the compute seam, only when served."""
        spec = ChartSpec.model_validate(panel.spec)
        if any(layer.mark != "line+envelope" for layer in spec.layers) or spec.signal:
            return {}
        ov = spec.overlays
        if meta.code_node:
            why = "a code output is fixed data: no operating profile, limit or last-week window"
            off = {"available": False, "reason": why}
            return {
                "flags": ov.model_dump(), "normal": off, "limit": off,
                "ghost": {**off, "loaded": False, "label": "last week"},
            }  # fmt: skip
        if self.compute is None:
            normal = unavailable_layer("normal band")
        else:
            try:
                normal = self.compute.normal(meta, series, step_ms, on=normal_on)
            except ComputeUnavailable as e:
                normal = unavailable_layer("normal band", e)
        limit = limit_payload(self.datasets, spec.y.context, meta, labels, width_px)
        ghost = ghost_payload(self.datasets, spec, meta, width_px) if ov.ghost else {
            "available": True, "loaded": "week" in spec.references, "label": "last week",
        }  # fmt: skip
        out = {"flags": ov.model_dump(), "normal": normal, "limit": limit, "ghost": ghost}
        for name, on in (("normal", normal_on), ("limit", ov.limit)):  # data only when on
            if not on:
                out[name] = without_data(out[name])
        return out

    async def set_overlays(
        self,
        panel_id: str,
        actor: Actor,
        normal: bool | None = None,
        limit: bool | None = None,
        ghost: bool | None = None,
    ) -> dict:
        """Toggle reference layers on a time panel; turning the ghost on fetches last week.
        Turning the normal band on opts the panel in to it (a compute feature, t2e5.7): its
        operating profile is computed then, and the y context picks up its normal range."""
        if normal:
            self._need_compute("normal", plain="leave the normal band off")
        ref = None
        if ghost:
            ref = await self.ensure_reference(panel_id, "week", actor)
        p = self.ws.set_overlays(
            panel_id, actor, normal=normal, limit=limit, ghost=ghost, reference=ref
        )
        if normal:
            await self.y_context(panel_id, actor)
        return {"panel": p.id, "overlays": p.spec["overlays"]}

    def _over_line_budget(
        self, dataset_id: str, meta: DatasetMeta, spec: ChartSpec, mark: str
    ) -> list[ValidationIssue]:
        """More series than a line chart draws (14y): members of one group become the fleet view
        (mark auto only); otherwise the most outstanding series are lines and the rest one
        "others" band (`series_cut`). Both are said in a warning. Percentiles and declared
        intervals cannot be pooled into a band: the series_budget refusal then stands."""
        if meta.representation == "quantile" or self.datasets.interval(dataset_id) is not None:
            return []
        _, result = self.datasets.get(dataset_id)
        labels = series_labels(result.series)
        sids = list(labels)
        not_fleet = ""
        member = member_label(list(labels.values()))
        if mark == "auto" and member is not None and self.compute is not None:
            cfg = self.fleets.last_config(dataset_id)
            try:
                # validates (percentiles, units, members)
                self.remote.panel_analysis(dataset_id, {"mark": "fleet", "fleet": cfg})
            except ValueError as e:
                not_fleet = f" (not drawn as a fleet of {member}s: {e})"
            else:
                spec.layers = [Layer(mark="fleet", data=dataset_id, fleet=cfg)]
                return [ValidationIssue(
                    rule="series_budget_fleet", severity="warning",
                    message=(
                        f"{len(sids)} series exceed the line budget ({LINE_SERIES_BUDGET}) and "
                        f"differ only by {member}: drawn as a fleet (spread band, median, "
                        "outlying members as lines; every member is in the band). Run "
                        f"fleet({dataset_id}) for the outlier tests and member counts"
                    ),
                )]  # fmt: skip
        order = rank(result.buckets, sids)
        keep, rest = order[: LINE_SERIES_BUDGET - 1], order[LINE_SERIES_BUDGET - 1 :]
        named = dict(zip(sids, names(sids, labels), strict=True))
        note = cut_note([named[s] for s in keep], [named[s] for s in rest], LINE_SERIES_BUDGET)
        spec.layers[0].top = {"keep": keep, "total": len(sids), "rank": RANK_TEXT, "note": note,
                              "others": [named[s] for s in rest]}  # fmt: skip
        return [ValidationIssue(rule="series_cut", severity="warning", message=note + not_fleet)]

    def panel_data(
        self,
        panel_id: str,
        width_px: int,
        marginal: bool = True,
        compute: frozenset[str] | None = None,
    ) -> dict:
        """What the UI draws for a panel: the render core, plus the compute features the panel
        opted in to (t2e5.7), narrowed to `compute` when the reader names some (None: all,
        empty: the render core only). `compute` in the answer lists the features served.

        Raises ComputeUnavailable when a feature to serve needs compute and none is attached,
        and ValueError (compute_required) when the reader asks a compute-only panel (analysis,
        filter) for its render core alone: it has no plain form."""
        panel = self.workspace.get_panel(panel_id)
        served = wanted(panel.spec, compute, marginal)
        if missing := (REQUIRED & _recorded(panel.spec)) - served:
            raise ValueError(
                f"compute_required: {panel_id} is compute output ({', '.join(sorted(missing))}) "
                "and has no render-core form; read it with its compute features"
            )
        if served and self.compute is None:
            plain = (
                "show its dataset as a new panel"
                if served & REQUIRED
                else "read it with compute=none"
            )
            raise ComputeUnavailable(served, plain)
        out = self._panel_payload(panel, width_px, served)
        out["compute"] = sorted(served)
        return out

    def _panel_payload(self, panel: Panel, width_px: int, served: frozenset[str]) -> dict:
        dataset_id = panel.dataset_ids[0]
        layer0 = panel.spec["layers"][0]
        if layer0["mark"] in ANALYSIS_MARKS:  # an analysis panel: its own payload, no series
            assert self.compute is not None  # panel_data refused it otherwise
            return {
                "panel": panel.to_dict(),
                "dataset": self.datasets.meta(dataset_id).to_dict(),
                **self.compute.analysis(panel, width_px),
            }
        representation = self.datasets.meta(dataset_id).representation
        if representation == "samples" and panel.spec["layers"][0]["mark"] == "heatmap":
            meta, columns = self.datasets.get_samples(dataset_id)
            return sample_heatmap_payload(
                panel, meta, columns, self.datasets.get_sample_row_labels(dataset_id)
            )
        if representation == "samples" and panel.spec["layers"][0]["mark"] == "bar":
            meta, columns = self.datasets.get_samples(dataset_id)
            return sample_bar_payload(
                panel, meta, columns, self.datasets.get_sample_row_labels(dataset_id)
            )
        if representation == "samples" and panel.spec["layers"][0]["mark"] in CUMULATIVE_KINDS:
            return sample_cumulative_payload(panel, *self.datasets.get_samples(dataset_id))
        if representation == "samples":
            return sample_histogram_payload(panel, *self.datasets.get_samples(dataset_id))
        if representation == "distribution":
            return self._distribution_panel_data(panel, dataset_id, width_px)
        meta, result = self.datasets.get(dataset_id)
        interval = self.datasets.interval(dataset_id)
        caution = self._type_caution(panel, meta)
        if (
            meta.representation == "quantile"
            or interval is not None
            or meta.calendar
            or not caution.mergeable
        ):
            # never re-aggregate percentiles over time (nor what may be one: an undetermined type,
            # t2e5.6), nor a declared interval (the interval of a coarser bucket is not the union
            # of its parts), nor calendar slots (they are no multiple of a coarser step): serve at
            # their own step
            table, effective_step = result.buckets, meta.step_ms
        else:
            table, effective_step = lod(
                result.buckets,
                meta.step_ms,
                TimeRange(meta.start_ms, meta.end_ms),
                width_px,
                meta.merge_kind,
            )
        labels = series_labels(result.series)
        series = series_payload(table, labels, interval)
        top = layer0.get("top")
        if top:  # over the line budget (14y): kept lines, the rest as one "others" band
            series = split(series, top["keep"], top.get("others", []))
        bundle = dataset_bundle(self.datasets, meta, result)
        caveats = self._time_summary(meta, result, self.clock(), bundle)["caveats"]
        states = bundle.companions.get("bucket_state")
        located = list(bundle.caveats)
        if (note := interval_note(meta.series_interval)) is not None:
            located.append(note)
        located += [gap_caveat(MemberGap(*g)) for g in meta.member_gaps]
        if meta.code_node:
            located.append(code_caveat(meta))
        if caution.undetermined:
            rises = only_rises(s["avg"] for s in series)
            located += [
                Caveat(code=code, severity="info", message=message, source="cautious")
                for code, message in caution_messages(caution, rises, meta.supplied)
            ]
        if top:
            located.append(
                Caveat(code="series_cut", severity="info", message=top["note"] + ".",
                       source="validator")
            )  # fmt: skip
        state_rows: list[dict] = []
        state_more = 0
        if states is not None:
            names = {sid: series_name(lb) for sid, lb in labels.items()}
            if not meta.coverage_by_presence:  # presence mode has no sample counts to judge
                located += interval_caveats(states, names, meta.step_ms, meta.resolution_ms)
            if effective_step != meta.step_ms:
                states = coarsen(states, effective_step)
            failed = [tuple(f) for f in meta.failed_spans]
            located += from_bucket_state(states, names, effective_step, failed)
            state_rows, state_more = rug_payload(states)
        if meta.failed_spans and not any(c.code == "untrusted_data" for c in located):
            # failed fetches are known from the dataset even when no series carries the state
            in_window = [
                (g, r)
                for a, b, r in meta.failed_spans
                if (g := grid(max(a, meta.start_ms), min(b, meta.end_ms), meta.step_ms))
            ]
            spans = runs(sorted({t for g, _ in in_window for t in g}), meta.step_ms)
            reasons = sorted({r for _, r in in_window})  # only failures inside the window
            total = format_duration(sum(b - a for a, b in spans))
            if spans:  # a failed span wholly outside the window says nothing about it
                located.append(
                    Caveat(
                        code="untrusted_data",
                        message=f"Data unknown for {total} ({'; '.join(reasons)}).",
                        where=Where(spans=spans),
                        source="bucket_state",
                    )
                )
        if any(c.code == "missing_data" for c in located) and "gaps" in caveats:
            caveats.remove("gaps")
        for c in located:
            if c.severity != "info" and c.code not in caveats:
                caveats.append(c.code)
        extra: dict = {}
        if "filter" in served and self.compute is not None:
            extra = self.compute.filter(panel, meta, width_px, labels)
        if extra:
            caveats.append("filtered")
        margin = None
        if "marginal" in served and self.compute is not None:
            margin = self.compute.marginal(panel, meta)
        overlays = self._overlays(
            panel, meta, series, labels, effective_step, width_px, "normal" in served
        )
        normal = overlays.get("normal") if "normal" in served else None
        if top and normal and normal.get("available") and overlays["flags"]["normal"]:
            # the normal band is per series: the "others" band has none, said instead (qas7)
            located.append(
                Caveat(code="others_no_normal", severity="info", message=NO_NORMAL,
                       source="validator")
            )  # fmt: skip
        return {
            **extra,
            "kind": "time",
            "marginal": margin,
            "index": index_payload(
                self.datasets, ChartSpec.model_validate(panel.spec), meta, result, width_px
            ),
            "overlays": overlays,
            "panel": panel.to_dict(),
            "dataset": meta.to_dict(),
            "effective_step_ms": effective_step,
            "series": series,
            "bucket_state": state_rows,
            "bucket_state_more": state_more,
            "located": [c.model_dump() for c in located],
            "caveats": caveats,
        }


async def _fetch_at(
    src: Source, expr: str, rng: TimeRange, step_ms: int, res_ms: int
) -> FetchResult:
    """Fetch at the query's series interval: only a source that measures it per metric
    (core.series_interval.mixed) is ever given one other than its own."""
    if res_ms == src.resolution_ms:
        return await src.fetch(expr, rng, step_ms)
    return await src.fetch(expr, rng, step_ms, resolution_ms=res_ms)  # type: ignore[call-arg]


def _semantics_flags(src) -> dict:
    """Source semantics the dataset needs when read back (only those that hold)."""
    sem = getattr(src, "semantics", None)
    spike = getattr(sem, "post_gap_increase_spike", None)  # PromQL-only; ES has no such profile
    out = {"post_gap_increase_spike": True} if spike is not None and spike.value else {}
    # the resolution was configured or measured: evidence of the series interval (bucket_state
    # confirms a cadence a little slower than the step with it); an assumed default is not
    origin = getattr(src, "resolution_origin", None)
    if origin in ("configured", "learned"):
        out["series_interval_known"] = True
    # a configured interval is exact; a learned one is per job, since the source-wide one is the
    # coarsest job's and would confirm a finer job's periodic loss as a cadence
    if origin == "configured":
        out["series_interval_exact"] = True
    elif origin == "learned":
        out["series_interval_by_job_ms"] = dict(getattr(src, "job_resolution_ms", {}))
    return out


def _es_field_stats(field: str) -> str:
    """catalog_scan's query for an Elasticsearch field: its per-bucket stats (avg/min/max/count)
    over all documents, the ES counterpart of a bare PromQL series name."""
    return json.dumps({"aggs": {"v": {"stats": {"field": field}}}})


def _series_stats(buckets) -> list:
    """Per-series sample statistics from a dataset's buckets (the bucket mean is the sample)."""
    df = buckets
    assert isinstance(df, pl.DataFrame)
    return [
        scan_series(g.sort("ts_ms")["avg"].to_list())
        for _, g in df.group_by("series_id", maintain_order=True)
    ]


def _reranked(panel_id: str, before: dict | None, after: dict | None) -> ValidationIssue | None:
    """A rescoped panel over the line budget ranks its series on the new time range (qas7): the
    lines kept may not be the original panel's. Said, with whether they changed."""
    if after is None:
        return None
    if before is None:
        same = f"{panel_id} drew every series as a line"
    elif list(before["keep"]) == list(after["keep"]):
        same = f"the same series as {panel_id} are kept"
    else:
        same = f"they differ from {panel_id}'s (which ranked its own time range)"
    return ValidationIssue(
        rule="series_cut_reranked",
        severity="warning",
        message=f"the lines kept over the line budget are ranked on the new time range: {same}",
    )


def _baseline_cover_ms(baseline: dict) -> int:
    """Time an analyze baseline spans: its window, or the sum of its reference windows."""
    wins = baseline.get("windows") or [baseline]
    total = 0
    for w in wins:
        try:
            start, end = w["start"], w["end"]
            total += int(
                (datetime.fromisoformat(end) - datetime.fromisoformat(start)).total_seconds() * 1000
            )
        except (KeyError, TypeError, ValueError):
            continue
    return total
