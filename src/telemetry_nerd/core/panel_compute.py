"""The seam between a panel payload's render core and its compute features (card t2e5.7;
spec design-docs/ui-layer-and-compute-server.md 4.3).

Render core (the UI layer, always served, needs no compute): the series at their level of detail,
bucket_state and the rug, n and missing per series, located caveats, the limit and last-week
layers, the indexed y view, and every distribution panel (histogram, heatmap, CDFs, and the
percentiles read from the same source buckets, spec 5.1 and 5.2).

Compute features (model output, opt-in only) are named in `FEATURES`. A panel records the features
its callers opted in to (`recorded`): show_marginal sets the marginal, filter() makes a filter
panel, an analysis mark makes an analysis panel, show(compute=["normal"]) or switching the band on
turns the normal band on. Having compute attached opts nothing in.

Every compute feature of a payload is built through `PanelCompute`. Today `LocalPanelCompute`
runs in the daemon; card t2e5.8 replaces it with a client of the separate compute server. With
no compute attached (`None`), any opt-in fails with `compute_unavailable` and nothing is drawn
plain in its place."""

from __future__ import annotations

from collections.abc import Iterable
from typing import TYPE_CHECKING, Protocol

from telemetry_nerd.charts.spec import ChartSpec
from telemetry_nerd.core import fleet_payloads
from telemetry_nerd.core.panel_payloads import marginal_payload, normal_payload, signal_payload
from telemetry_nerd.model.time import format_duration

if TYPE_CHECKING:
    from telemetry_nerd.core.service import TelemetryService
    from telemetry_nerd.workspace.store import Panel

#: every compute feature a panel payload can carry, and what it is
FEATURES: dict[str, str] = {
    "marginal": "the marginal histogram against a reference time range (show_marginal)",
    "filter": "a filter() panel: the filtered series, the raw and removed series, the filter",
    "normal": "the seasonal normal band from the operating profile",
    "analysis": (
        "an analysis panel (spc, fleet, seasonal, littles, spectrum, spectrogram): its whole "
        "payload is model output"
    ),
}
#: panels whose whole payload is compute output: they have no plain form
ANALYSIS_MARKS = frozenset({"spc", "fleet", "seasonal", "littles", "spectrum", "spectrogram"})
#: features a panel cannot be drawn without (a filter panel's series are the filter's output)
REQUIRED = frozenset({"analysis", "filter"})
#: what `show(compute=...)` can opt in to; the others have their own call (show_marginal,
#: filter, an analysis mark), and naming it is the opt-in
SHOW_FEATURES = frozenset({"normal"})
_HOW = {
    "marginal": "show_marginal",
    "filter": "filter()",
    "analysis": "show with the analysis mark (spc, fleet, seasonal, ...)",
}
NONE = "none"


class ComputeUnavailable(ValueError):
    """A call opted in to compute features and no compute is attached (spec 4.3)."""

    code = "compute_unavailable"

    def __init__(self, features: Iterable[str], plain: str = "drop the compute opt-in") -> None:
        self.features = sorted(features)
        names = ", ".join(self.features)
        super().__init__(
            f"compute_unavailable: {names} {'needs' if len(self.features) == 1 else 'need'} a "
            f"compute server and none is attached; {plain} to draw the plain chart"
        )


def parse_features(raw: str | Iterable[str] | None) -> frozenset[str] | None:
    """A compute opt-in as given by a caller: None (not given), "none" or "" (render core only),
    a comma-separated string or a list of feature names. Unknown names are refused by name."""
    if raw is None:
        return None
    items = raw.split(",") if isinstance(raw, str) else list(raw)
    names = {str(x).strip() for x in items} - {"", NONE}
    unknown = sorted(names - FEATURES.keys())
    if unknown:
        raise ValueError(
            f"unknown compute feature {', '.join(map(repr, unknown))}: the panel compute features "
            f"are {', '.join(FEATURES)} (or {NONE!r} for the render core only)"
        )
    return frozenset(names)


def show_features(raw: str | Iterable[str] | None) -> frozenset[str]:
    """What `show(compute=...)` opts the new panel in to; features with their own call are
    refused with the call that opts in to them."""
    names = parse_features(raw) or frozenset()
    elsewhere = sorted(names - SHOW_FEATURES)
    if elsewhere:
        raise ValueError(
            f"show(compute=...) opts in to {', '.join(sorted(SHOW_FEATURES))} only; "
            + "; ".join(f"{n}: use {_HOW[n]}" for n in elsewhere)
        )
    return names


def recorded(spec: dict) -> frozenset[str]:
    """The compute features a panel's callers opted in to, as its spec records them."""
    layers = spec.get("layers") or [{}]
    marks = {layer.get("mark") for layer in layers}
    out: set[str] = set()
    if marks & ANALYSIS_MARKS:
        out.add("analysis")
    if spec.get("signal"):
        out.add("filter")
    if spec.get("marginal"):
        out.add("marginal")
    overlays = spec.get("overlays") or {}
    if marks == {"line+envelope"} and not spec.get("signal") and overlays.get("normal"):
        out.add("normal")
    return frozenset(out)


def wanted(spec: dict, requested: frozenset[str] | None, marginal: bool = True) -> frozenset[str]:
    """The features a payload serves: those the panel opted in to, narrowed to `requested` when
    the reader names some (None: all of them). `marginal=False` is the older way to skip it."""
    out = recorded(spec)
    if requested is not None:
        out &= requested
    if not marginal:
        out -= {"marginal"}
    return out


class PanelCompute(Protocol):
    """What the render core asks of compute for a panel payload. t2e5.8 implements it as a
    client of the compute server; each method returns plain JSON-able dicts."""

    def analysis(self, panel: Panel, width_px: int) -> dict: ...

    def filter(self, panel: Panel, meta, width_px: int, labels: dict) -> dict: ...

    def marginal(self, panel: Panel, meta) -> dict | None: ...

    def normal(self, meta, series: list[dict], step_ms: int, on: bool) -> dict: ...


class LocalPanelCompute:
    """The compute features, run in the daemon until the compute server exists (t2e5.8)."""

    def __init__(self, svc: TelemetryService) -> None:
        self.svc = svc

    def analysis(self, panel: Panel, width_px: int) -> dict:
        svc = self.svc
        dataset_id = panel.dataset_ids[0]
        layer0 = panel.spec["layers"][0]
        mark = layer0["mark"]
        if mark == "spectrum":
            return svc.signal.spectrum_panel(
                dataset_id, layer0.get("min_period_ms"), layer0.get("max_period_ms"), width_px
            )
        if mark == "spc":
            w = (layer0.get("windows") or [None])[0]
            return svc.diagnostics.panel(
                dataset_id,
                w["start_ms"] if w else None,
                w["end_ms"] if w else None,
                layer0.get("spc"),
            )
        if mark == "fleet":
            cfg = layer0.get("fleet") or {}
            out = svc.fleets.panel(dataset_id, cfg)
            out["heat"] = fleet_payloads.heat(svc.fleets, dataset_id, cfg)
            out["cloud"] = fleet_payloads.cloud(svc.fleets, dataset_id, cfg)
            return out
        if mark == "seasonal":
            return svc.seasonal.panel(dataset_id, layer0["seasonal"])
        if mark == "littles":
            return svc.littles.panel(layer0["littles"])
        if mark == "spectrogram":
            from telemetry_nerd.analysis.distlod import FACET_HEIGHT_SINGLE

            return svc.signal.spectrogram_panel(
                dataset_id, layer0["segment_ms"], layer0["overlap"], FACET_HEIGHT_SINGLE
            )
        raise ValueError(f"{mark!r} is not an analysis mark")

    def filter(self, panel: Panel, meta, width_px: int, labels: dict) -> dict:
        return signal_payload(self.svc.datasets, panel, meta, width_px, labels)

    def marginal(self, panel: Panel, meta) -> dict | None:
        return marginal_payload(self.svc.datasets, ChartSpec.model_validate(panel.spec), meta)

    def normal(self, meta, series: list[dict], step_ms: int, on: bool) -> dict:
        """The band when `on`; switched off, only whether it can be switched on (its profile is
        computed when it is, not before: computing it is itself compute)."""
        profile = self.svc.profiles.cached(meta.source, meta.expr)
        if not on and profile is None:
            return {"available": True, "label": "normal range (computed when switched on)"}
        window = format_duration(profile.window_ms) if profile else ""
        return normal_payload(profile, series, step_ms, window)


def unavailable_layer(feature: str) -> dict:
    """An overlay layer compute would draw, with no compute attached: shown as unavailable."""
    return {
        "available": False,
        "reason": f"no compute server attached: the {feature} is a compute feature",
    }
