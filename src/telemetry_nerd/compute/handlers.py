"""The fourteen compute methods (spec 2.7): the sync halves of the ops (spec 1.3), run over a
request's exported inputs (`compute.view.InputView`) with everything they used to look up through
a callable resolved by the daemon (`protocol.Context`). No handler calls back into the daemon.

The compute process holds no state between requests, only caches keyed by immutable handles
(a profile's hourly history and the seasonal shapes re-fitted from it)."""

from __future__ import annotations

import copy
from collections import OrderedDict
from collections.abc import Callable
from pathlib import Path
from types import SimpleNamespace
from typing import Any

from telemetry_nerd.charts.name_facts import Facts, facts_from_name
from telemetry_nerd.charts.spec import ChartSpec
from telemetry_nerd.compute import protocol as P
from telemetry_nerd.compute.view import InputView, write_frame_output
from telemetry_nerd.core.fleet_ops import FleetOps
from telemetry_nerd.core.littles_ops import LittlesOps
from telemetry_nerd.core.profiles import (
    Hourly,
    OperatingProfile,
    ProfileCounts,
    SeasonalShapes,
    counts_apply,
    hourly_of,
    profile_counts,
    seasonal_shapes,
    seasonal_wanted,
)
from telemetry_nerd.core.seasonal_dist_ops import SeasonalDistOps
from telemetry_nerd.core.seasonal_ops import SeasonalOps
from telemetry_nerd.core.series_diagnostics import SeriesDiagnostics
from telemetry_nerd.core.signal_ops import SignalOps
from telemetry_nerd.core.verdict_ops import VerdictOps
from telemetry_nerd.datasets.store import DatasetMeta
from telemetry_nerd.model.series import FetchResult

HOUR_MS = 3_600_000


class Reply:
    """A handler's answer: the value, and output tables written for the daemon to ingest."""

    def __init__(self, value: Any, outputs: list[P.Output] | None = None) -> None:
        self.value = value
        self.outputs = outputs or []


class _Lru[V]:
    def __init__(self, size: int) -> None:
        self.size = size
        self.items: OrderedDict[Any, V] = OrderedDict()

    def get(self, key, make: Callable[[], V]) -> V:
        if key in self.items:
            self.items.move_to_end(key)
            return self.items[key]
        v = self.items[key] = make()
        if len(self.items) > self.size:
            self.items.popitem(last=False)
        return v


# caches keyed by immutable handles (the hourly handle names the profile and its computation)
_HOURLY: _Lru[Hourly | None] = _Lru(8)
_SHAPES: _Lru[SeasonalShapes | None] = _Lru(32)
_COUNTS: _Lru[ProfileCounts | None] = _Lru(32)


class RequestView(InputView):
    """The inputs of one request, plus the metas of their ancestors (read by the uncertainty
    walk, never their rows), and the statistics the handlers record (returned to the daemon,
    which records them: `DatasetStore.record_statistics`)."""

    def __init__(self, params: P.Params) -> None:
        super().__init__({h: Path(i.dir) for h, i in params.inputs.items()})
        self._ancestors = {k: DatasetMeta(**v) for k, v in params.ctx.metas.items()}
        self.recorded: list[dict] = []

    def meta(self, dataset_id: str) -> DatasetMeta:
        if dataset_id not in self._dirs and dataset_id in self._ancestors:
            return self._ancestors[dataset_id]
        return super().meta(dataset_id)

    def record_statistics(self, stats: list[dict]) -> None:
        self.recorded += copy.deepcopy(stats)


class Ctx:
    """One request: its view, the resolved lookups, the ops built over them."""

    def __init__(self, params: P.Params) -> None:
        self.params = params
        self.c = params.ctx
        self.view = RequestView(params)
        self.missed: set[tuple[str, str]] = set()
        self.signal = SignalOps(self.view, self.facts)  # type: ignore[arg-type]

    def facts(self, source: str, metric: str) -> Facts:
        f = self.c.facts.get(source, {}).get(metric)
        if f is None:
            self.missed.add((source, metric))
            return facts_from_name(metric)
        return Facts(f.unit, f.type, f.unit_provenance, f.statistic)

    # --- the operating profile -------------------------------------------------------------------
    def profile(self) -> OperatingProfile | None:
        pw = self.c.profile
        return None if pw is None else OperatingProfile.model_validate(pw.json)

    def _hourly(self) -> Hourly | None:
        pw = self.c.profile
        if pw is None or pw.hourly is None:
            return None
        handle = pw.hourly
        return _HOURLY.get(handle, lambda: hourly_of(FetchResult(*self.view.frame(handle))))

    def shapes(self, source: str, expr: str, start_ms: int, end_ms: int) -> SeasonalShapes | None:
        p = self.profile()
        if p is None or not seasonal_wanted(p) or self.c.profile.hourly is None:
            return None
        hourly = self._hourly()
        if hourly is None:
            return None
        key = (self.c.profile.hourly, start_ms // HOUR_MS, end_ms // HOUR_MS)
        return _SHAPES.get(key, lambda: seasonal_shapes(p, hourly, start_ms, end_ms))

    def counts(self, source: str, expr: str, start_ms: int, end_ms: int) -> ProfileCounts | None:
        p = self.profile()
        if p is None or not counts_apply(p) or self.c.profile.hourly is None:
            return None
        hourly = self._hourly()
        if hourly is None:
            return None
        key = (self.c.profile.hourly, start_ms // p.step_ms, end_ms // p.step_ms)
        return _COUNTS.get(key, lambda: profile_counts(p, hourly, start_ms, end_ms))

    # --- ops -------------------------------------------------------------------------------------
    def diagnostics(self) -> SeriesDiagnostics:
        return _Diagnostics(self)

    def fleets(self) -> FleetOps:
        return FleetOps(self.view, self.signal, self.facts)  # type: ignore[arg-type]

    def seasonal(self) -> SeasonalOps:
        periods = list(self.c.profile_period)
        return SeasonalOps(self.view, self.signal, _no_query, lambda s, e: periods)  # type: ignore[arg-type]

    def littles(self) -> LittlesOps:
        def nope(*a, **k):
            raise RuntimeError("compute never fetches (spec 2.6)")

        return LittlesOps(self.view, _no_query, nope, self.facts, nope, nope, nope, nope)  # type: ignore[arg-type]


async def _no_query(*a, **k):
    raise RuntimeError("compute never fetches (spec 2.6)")


class _Diagnostics(SeriesDiagnostics):
    """SeriesDiagnostics over a request: its live siblings, ratios and history are the daemon's
    (`sibling_of`, `ratio_of`, `history_of` searched the daemon's whole store)."""

    def __init__(self, ctx: Ctx) -> None:
        super().__init__(ctx.signal, ctx.shapes, None, ctx.counts)
        self._ctx = ctx

    def sibling_of(self, dataset_id: str) -> str | None:
        return self._ctx.c.siblings.get(dataset_id)

    def ratio_of(self, dataset_id: str) -> tuple[str, str] | None:
        r = self._ctx.c.ratios.get(dataset_id)
        return (r[0], r[1]) if r else None

    def history_of(self, dataset_id: str) -> str | None:
        return self._ctx.c.history.get(dataset_id)


# --- handlers ------------------------------------------------------------------------------------


def spectrum_summary(ctx: Ctx, a: P.SpectrumArgs) -> Reply:
    return Reply(ctx.signal.spectrum_summary(a.dataset, a.top, a.min_period_ms, a.max_period_ms))


def diagnostics_summary(ctx: Ctx, a: P.DiagnosticsArgs) -> Reply:
    out = ctx.diagnostics().summary(a.dataset, a.start_ms, a.end_ms, a.ref, ctx.params.now_ms)
    return Reply(out)


def seasonal_summary(ctx: Ctx, a: P.SeasonalArgs) -> Reply:
    return Reply(ctx.seasonal().summary(a.dataset, a.cfg))


def seasonal_dist_compare(ctx: Ctx, a: P.SeasonalDistArgs) -> Reply:
    out, last = SeasonalDistOps(ctx.view, _no_query).judge(a.dataset, a.plan, a.threshold)  # type: ignore[arg-type]
    return Reply({"out": out, "last": last})


def fleet_summary(ctx: Ctx, a: P.FleetArgs) -> Reply:
    return Reply(ctx.fleets().summary(a.dataset, a.by, a.scale, a.normalise, a.band_window))


def signal_filter(ctx: Ctx, a: P.FilterArgs) -> Reply:
    from telemetry_nerd.analysis.filters import FilterSpec

    spec = FilterSpec(a.kind, a.period_ms, a.period_hi_ms)  # type: ignore[arg-type]
    meta, result, extra = ctx.signal.filter(a.dataset, spec, a.reason)
    out = write_frame_output(Path(ctx.params.out_dir or "."), "filtered", result, {})
    return Reply({"meta": meta.id, **extra}, [P.Output(name="filtered", dir=str(out))])


def littles_summary(ctx: Ctx, a: P.LittlesArgs) -> Reply:
    return Reply(ctx.littles().summary(a.cfg))


def verdict_judge(ctx: Ctx, a: P.VerdictArgs) -> Reply:
    ops = VerdictOps(SimpleNamespace(datasets=ctx.view), ctx.view)  # type: ignore[arg-type]
    return Reply(ops.judge(a.job))


def profile_compute(ctx: Ctx, a: P.ProfileComputeArgs) -> Reply:
    from telemetry_nerd.analysis.profile import compute_profile

    buckets, series = ctx.view.frame(a.history)
    stats = compute_profile(
        buckets, series, start_ms=a.start_ms, end_ms=a.end_ms, step_ms=a.step_ms,
        extremes=a.extremes, kind=a.kind, tz=a.tz,  # type: ignore[arg-type]
    )  # fmt: skip
    return Reply(stats.model_dump(mode="json"))


def profile_reference(ctx: Ctx, a: P.ProfileReferenceArgs) -> Reply:
    from telemetry_nerd.core.profiles import profile_reference_rows

    profile = ctx.profile()
    hourly = ctx._hourly()
    _, cur = ctx.view.get(a.dataset)
    result, label = profile_reference_rows(ctx.view.meta(a.dataset), cur, profile, hourly)
    out = write_frame_output(Path(ctx.params.out_dir or "."), "reference", result, {})
    return Reply({"label": label}, [P.Output(name="reference", dir=str(out))])


def panel_analysis(ctx: Ctx, a: P.PanelAnalysisArgs) -> Reply:
    layer0, dataset_id = a.layer, a.dataset
    mark = layer0["mark"]
    if mark == "spectrum":
        return Reply(ctx.signal.spectrum_panel(
            dataset_id, layer0.get("min_period_ms"), layer0.get("max_period_ms"), a.width_px
        ))  # fmt: skip
    if mark == "spc":
        w = (layer0.get("windows") or [None])[0]
        return Reply(ctx.diagnostics().panel(
            dataset_id, w["start_ms"] if w else None, w["end_ms"] if w else None,
            layer0.get("spc"),
        ))  # fmt: skip
    if mark == "fleet":
        from telemetry_nerd.core import fleet_payloads

        cfg = layer0.get("fleet") or {}
        fleets = ctx.fleets()
        out = fleets.panel(dataset_id, cfg)
        out["heat"] = fleet_payloads.heat(fleets, dataset_id, cfg)
        out["cloud"] = fleet_payloads.cloud(fleets, dataset_id, cfg)
        return Reply(out)
    if mark == "seasonal":
        return Reply(ctx.seasonal().panel(dataset_id, layer0["seasonal"]))
    if mark == "littles":
        return Reply(ctx.littles().panel(layer0["littles"]))
    if mark == "spectrogram":
        from telemetry_nerd.analysis.distlod import FACET_HEIGHT_SINGLE

        return Reply(ctx.signal.spectrogram_panel(
            dataset_id, layer0["segment_ms"], layer0["overlap"], FACET_HEIGHT_SINGLE
        ))  # fmt: skip
    raise ValueError(f"{mark!r} is not an analysis mark")


def panel_filter(ctx: Ctx, a: P.PanelFilterArgs) -> Reply:
    from telemetry_nerd.core.panel_payloads import signal_payload
    from telemetry_nerd.workspace.store import Panel

    panel = Panel(**a.panel)
    return Reply(signal_payload(ctx.view, panel, ctx.view.meta(a.dataset), a.width_px, a.labels))


def panel_marginal(ctx: Ctx, a: P.PanelMarginalArgs) -> Reply:
    from telemetry_nerd.core.panel_payloads import marginal_payload

    spec = ChartSpec.model_validate(a.spec)
    return Reply(marginal_payload(ctx.view, spec, ctx.view.meta(a.dataset)))


def panel_normal(ctx: Ctx, a: P.PanelNormalArgs) -> Reply:
    from telemetry_nerd.analysis.profile import RangeStats, Seasonal
    from telemetry_nerd.core.panel_payloads import normal_payload

    p = a.profile
    profile = None if p is None else SimpleNamespace(
        extremes=p.extremes, stale=p.stale,
        series=[SimpleNamespace(
            labels=s.labels, range=RangeStats.model_validate(s.range),
            seasonal=None if s.seasonal is None else Seasonal.model_validate(s.seasonal),
        ) for s in p.series],
    )  # fmt: skip
    return Reply(normal_payload(profile, a.series, a.step_ms, a.window))


HANDLERS: dict[str, Callable[[Ctx, Any], Reply]] = {
    "panel.analysis": panel_analysis,
    "panel.filter": panel_filter,
    "panel.marginal": panel_marginal,
    "panel.normal": panel_normal,
    "spectrum.summary": spectrum_summary,
    "diagnostics.summary": diagnostics_summary,
    "seasonal.summary": seasonal_summary,
    "seasonal_dist.compare": seasonal_dist_compare,
    "fleet.summary": fleet_summary,
    "signal.filter": signal_filter,
    "littles.summary": littles_summary,
    "verdict.judge": verdict_judge,
    "profile.compute": profile_compute,
    "profile.reference": profile_reference,
}
assert set(HANDLERS) == set(P.METHODS), "every protocol method has its handler"


def handle(method: str, params: P.Params) -> P.Result:
    """Run one method. Raises what the handler raises (the server maps it to an error)."""
    args = P.decode_as(params.args, P.METHODS[method])
    ctx = Ctx(params)
    reply = HANDLERS[method](ctx, args)
    return P.Result(
        value=reply.value,
        outputs=reply.outputs,
        notes=[f"facts_missed:{s}/{m}" for s, m in sorted(ctx.missed)],
        statistics=ctx.view.recorded,
    )
