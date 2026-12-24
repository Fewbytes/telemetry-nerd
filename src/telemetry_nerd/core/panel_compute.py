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

Every compute feature of a payload is built through `PanelCompute`: `compute.client.
RemotePanelCompute`, a client of the compute worker pool (69ix.21). With no compute attached
(`None`, TN_COMPUTE=off) or compute unable to answer, any opt-in fails with `compute_unavailable`
(with its `reason`, spec 5.1) and nothing is drawn plain in its place."""

from __future__ import annotations

from collections.abc import Iterable
from typing import TYPE_CHECKING, Protocol

if TYPE_CHECKING:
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


#: what works with no compute at all (spec 5.1 `without_compute`, 5.4)
WITHOUT_COMPUTE = (
    "query, show (plain marks), plot_data, plot_csv, query_distribution, fraction_over, the "
    "catalog, workspace and evidence tools all work now."
)
INSTALL_DOC = "https://github.com/Fewbytes/telemetry-nerd/blob/master/docs/install.md#compute"
#: why compute could not answer (spec 5.1), as the message says it
REASONS = {
    "disabled": "compute is turned off for this daemon (TN_COMPUTE=off: agent-only mode)",
    "not_installed": "the Telemetry Nerd compute package (Python) is not installed on this machine",
    "version_mismatch": "the installed compute package is not the version this daemon needs",
    "crashed": "the compute process crashed",
    "crash_loop": "the compute process keeps crashing, so compute is paused for a minute",
    "timeout": "the computation ran past its deadline and was stopped",
}


class ComputeUnavailable(ValueError):
    """A call needs compute and compute cannot answer (spec 4.3 of the UI-layer spec; reasons:
    spec 5.1 of the Rust-daemon design). `str()` is the one-line refusal; `payload()` the
    structured answer a tool returns (error, reason, feature, message, ask_user, ...)."""

    code = "compute_unavailable"

    def __init__(
        self,
        features: Iterable[str],
        plain: str = "drop the compute opt-in",
        *,
        reason: str = "disabled",
        detail: str | None = None,
        log: str | None = None,
    ) -> None:
        self.features = sorted(features)
        self.plain = plain
        self.reason = reason
        self.detail = detail
        self.log = log or None
        super().__init__(self._text())

    def _text(self) -> str:
        names = ", ".join(self.features)
        needs = "needs" if len(self.features) == 1 else "need"
        if self.reason == "disabled":
            return (
                f"compute_unavailable: {names} {needs} a compute server and none is attached; "
                f"{self.plain} to draw the plain chart"
            )
        why = REASONS.get(self.reason, self.reason)
        return (
            f"compute_unavailable: {names} {needs} the compute process and {why}"
            + (f" ({self.detail})" if self.detail else "")
            + f"; {self.plain} to draw the plain chart"
        )

    def retarget(self, features: Iterable[str]) -> None:
        """Name the caller's feature (the pool raises with its own placeholder)."""
        self.features = sorted(features)
        self.args = (self._text(),)

    def ask_user(self) -> str | None:
        if self.reason == "not_installed":
            return (
                "Ask the user whether to install it. It needs Python >= 3.12 and uv; see "
                f"{INSTALL_DOC}. Do not install anything without the user's permission. Nothing "
                "needs restarting: the next call finds it."
            )
        if self.reason == "version_mismatch":
            return (
                "Ask the user whether to reinstall the compute package at this daemon's version "
                f"(uv tool install --reinstall, see {INSTALL_DOC}). Do not install anything "
                "without the user's permission."
            )
        if self.reason in ("crashed", "crash_loop"):
            return "Retry once; if it fails again, tell the user and report the issue."
        if self.reason == "timeout":
            return "Narrow the time range (or a coarser step) and retry."
        return None

    def payload(self) -> dict:
        out = {
            "error": self.code,
            "reason": self.reason,
            "feature": ", ".join(self.features),
            "features": self.features,
            "message": str(self),
            "without_compute": WITHOUT_COMPUTE,
        }
        if (ask := self.ask_user()) is not None:
            out["ask_user"] = ask
        if self.reason in ("not_installed", "version_mismatch"):
            out["install_doc"] = INSTALL_DOC
        if self.log:
            out["log"] = self.log
        return out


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


def unavailable_layer(feature: str, why: ComputeUnavailable | None = None) -> dict:
    """An overlay layer compute would draw, with no compute attached (or compute unable to
    answer: `why`): shown as unavailable, with the reason (spec 5.1)."""
    if why is None or why.reason == "disabled":
        return {
            "available": False,
            "reason": f"no compute server attached: the {feature} is a compute feature",
        }
    return {
        "available": False,
        "reason": f"compute unavailable: the {feature} is a compute feature and "
        f"{REASONS.get(why.reason, why.reason)}",
        "compute_reason": why.reason,
    }
