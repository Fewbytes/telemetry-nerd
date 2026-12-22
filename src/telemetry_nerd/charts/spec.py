# src/telemetry_nerd/charts/spec.py
"""Declarative chart spec + validator. Rules are errors, not taste (spec §6.3)."""

from __future__ import annotations

from typing import Any, Literal

from pydantic import BaseModel, ConfigDict, Field, computed_field, model_validator

from telemetry_nerd.charts.dataview import SignalViews
from telemetry_nerd.charts.name_facts import facts_from_name
from telemetry_nerd.charts.units import Lookup, infer_unit_with_provenance
from telemetry_nerd.charts.yview import MAX_SUGGESTIONS, YView
from telemetry_nerd.model.discovery import MetricType
from telemetry_nerd.model.distribution import DEFAULT_QUANTILES, QUANTILE_CHOICES

LINE_SERIES_BUDGET = 5
Mark = Literal[
    "line+envelope",
    "heatmap",
    "percentiles",
    "histogram",
    "ecdf",
    "quantile_curve",
    "ccdf",
    "qq",
    "spectrum",
    "spectrogram",
    "spc",
    "seasonal",
    "fleet",
    "littles",
    "bar",
]
SPECTRAL_MARKS = {"spectrum", "spectrogram"}
WINDOW_MARKS = {"histogram", "ecdf", "quantile_curve", "ccdf", "qq"}
SAMPLE_MARKS = {
    "ecdf",
    "quantile_curve",
    "ccdf",
    "qq",
    "histogram",
    "heatmap",
    "bar",
}  # marks that draw a windowless sample dataset (representation "samples")
DISTRIBUTION_MARKS = {"heatmap", "percentiles", *WINDOW_MARKS}
MAX_QUANTILES = 4
FACET_BUDGET = 12
MAX_WINDOWS = 4


class BarSpec(BaseModel):
    """Bar mark rules of spec section 3: amounts encode length, so the baseline is zero and the
    scale linear. Ratios the caller declared (graphing guide section 3 'Ratio vs baseline', section
    4) are the one other form: baseline 1 on a log scale, bars growing from 1 up or down. `validate`
    refuses any other baseline and scale. `intervals`: per column, the caller's [lo, hi] per row
    (None where there is none), drawn as whiskers."""

    order: Literal["descending", "given"] = "descending"  # "given": labels carry an inherent order
    baseline: float = 0.0
    scale: Literal["linear", "log"] = "linear"
    intervals: dict[str, list[tuple[float, float] | None]] | None = None
    # amount bars whose values look like ratios (plot_table.ratio_suspicion): the panel's caveat
    suspected_ratio: bool = False

    @property
    def ratio(self) -> bool:
        return self.baseline == 1 and self.scale == "log"


RATIO_BARS = BarSpec(baseline=1.0, scale="log")


class Window(BaseModel):
    start_ms: int
    end_ms: int
    label: str = ""


class Layer(BaseModel):
    mark: Mark
    data: str
    windows: list[Window] = Field(default_factory=list)  # histogram/ecdf: windows compared
    columns: list[str] = Field(default_factory=list)  # samples: the columns compared, no time
    color: Literal["count", "density"] = "count"  # heatmap colour
    # percentiles: which bands (also the initial chips of a heatmap's percentile view)
    quantiles: list[float] = Field(default_factory=lambda: list(DEFAULT_QUANTILES))
    role: Literal["main", "context"] = "main"  # context: the raw series behind a filtered panel
    segment_ms: int | None = None  # spectrogram window (explicit in provenance)
    overlap: float | None = Field(default=None, ge=0, lt=0.95)
    min_period_ms: int | None = None
    max_period_ms: int | None = None
    seasonal: dict | None = None  # compare_seasonal config: tz, exclude, reference datasets
    spc: dict | None = None  # analyze reference baseline: scheme, tz, reference datasets
    fleet: dict | None = None  # fleet config: by, scale, normalise
    littles: dict | None = None  # check_littles_law config: datasets per role, grid, windows
    #: over the line budget (14y): {"keep": [series ids drawn as lines], "total": n,
    #: "rank": how they were chosen, "note": what was summarised}; the rest are one band
    top: dict | None = None
    bar: BarSpec = Field(default_factory=BarSpec)  # read only by the bar mark


class YLimit(BaseModel):
    """A line drawn on a panel from catalog context (bead 2as.15): a hard limit (`bounded_by`),
    a threshold (`threshold_by` or a `thresholds` claim) or a reference series (`same_quantity`).

    A metric target has its own dataset over the panel's window and step; a constant threshold has
    only `value`. Every line says where it came from: no unexplained numbers."""

    metric: str
    dataset: str | None = None  # time dataset of the target; None for a constant
    hi: float  # the largest value on the line: what the y range must include for a limit
    basis: str = "bounded_by"  # how the context was derived, shown on hover
    kind: Literal["limit", "threshold", "reference"] = "limit"
    label: str | None = None
    origin: str | None = None  # pack / claude / user / stats ...
    confidence: float | None = None
    tone: Literal["bad", "warn", "info"] | None = None  # thresholds
    value: float | None = None  # a constant threshold


class YReframe(BaseModel):
    """A proposed way to show this metric so the picture carries its own context. Never applied
    silently: accepting one creates a new panel and leaves this one as it is."""

    title: str
    reason: str
    basis: str
    expr: str  # the replacement expression over the same window and step
    kind: Literal["substitute", "percent_of_limit", "headroom"]
    unit: str | None = None


class YProfile(BaseModel):
    """Operating range (robust, long window); filled by the T1 operating profile (2as.7)."""

    lo: float
    hi: float
    label: str = "normal range"


class YTypical(BaseModel):
    """Observed characteristic range from a sample scan (telemetry-nerd-4f1): descriptive, it
    shifts over time and is shown with its basis; never a bound."""

    lo: float
    hi: float
    label: str = "typical range"
    basis: str  # one line: window, quantiles, samples, when


class YContext(BaseModel):
    """Catalog-derived inputs to the y range. A reference exists when a limit or profile does."""

    natural_lo: float | None = None
    natural_hi: float | None = None
    bounds: str | None = None  # the catalog claim the natural bounds came from
    bounds_origin: str | None = None  # catalog origin, "rule" (derived), or "claude" (asserted)
    bounds_basis: str | None = None  # one line: why the bounds hold (derivation rule, assertion)
    bounds_confidence: float | None = None  # of a derived bound; None = the catalog's own claim
    lines: list[YLimit] = Field(
        default_factory=list
    )  # every context line: limits, thresholds, references
    reframes: list[YReframe] = Field(default_factory=list)
    profile: YProfile | None = None
    typical: YTypical | None = None  # the catalog's observed range (scan), not a bound
    notes: list[str] = Field(default_factory=list)  # honest gaps, shown to the user

    @model_validator(mode="before")
    @classmethod
    def _from_single_limit(cls, data: Any) -> Any:
        """Panels stored before context lines carried one `limit`: it is the one line."""
        if isinstance(data, dict) and data.get("limit") and not data.get("lines"):
            return {**data, "lines": [data["limit"]]}
        return data

    @computed_field  # type: ignore[prop-decorator]
    @property
    def limit(self) -> YLimit | None:
        """The strongest hard limit (largest value): the one the y range must include."""
        return max(
            (ln for ln in self.lines if ln.kind == "limit"), key=lambda ln: ln.hi, default=None
        )

    @property
    def has_reference(self) -> bool:
        return self.limit is not None or self.profile is not None


class AssertedBounds(BaseModel):
    """Natural bounds Claude vouches for on a derived expression (bead f2z). None = open side."""

    model_config = ConfigDict(extra="forbid")
    lo: float | None = Field(default=None, allow_inf_nan=False)
    hi: float | None = Field(default=None, allow_inf_nan=False)
    by: str = "claude"

    @model_validator(mode="after")
    def _shape(self) -> AssertedBounds:
        if self.lo is None and self.hi is None:
            raise ValueError("bounds need bounds_lo, bounds_hi or both")
        if self.lo is not None and self.hi is not None and not self.lo < self.hi:
            raise ValueError("bounds need bounds_lo < bounds_hi")
        return self


class AssertedMetricType(BaseModel):
    """The metric type the caller vouches for (counter, gauge, histogram...), with who said so."""

    model_config = ConfigDict(extra="forbid")
    type: MetricType
    by: str = "claude"


class YAxis(BaseModel):
    range_mode: Literal["data", "reference", "semantic"] = "data"
    unit: str | None = None
    # Where `unit` came from: an explicit caller value, or a suffix hint from
    # the metric name. None means an unknown unit (UI labels that honestly).
    unit_provenance: str | None = None
    label: str | None = None
    views: list[YView] = Field(
        default_factory=list, max_length=MAX_SUGGESTIONS
    )  # Claude's suggestions
    selected: YView | None = None  # the user's pick; None = auto
    context: YContext | None = None
    asserted_bounds: AssertedBounds | None = None  # kept so a refreshed context re-applies it
    asserted_type: AssertedMetricType | None = None  # caller-supplied provenance, as for unit


class Reference(BaseModel):
    mode: Literal["previous", "week", "profile"]
    label: str
    start_ms: int
    end_ms: int
    shift_ms: int
    series: str  # time dataset over the reference window (same expr, step, source)
    dist: str | None = None  # distribution over the reference window (histogram-backed panels)
    dist_current: str | None = None  # distribution over the panel window


class Marginal(BaseModel):
    reference: Literal["previous", "week", "profile"]
    author: Literal["claude", "user"] = "user"
    reason: str | None = Field(default=None, max_length=160)


class Overlays(BaseModel):
    """Reference layers drawn under/over the data (bead 2as.11). Each is drawn only if it exists."""

    #: seasonal normal band from the operating profile: a compute feature, so off unless the
    #: caller opts in (spec ui-layer-and-compute-server 4.3; t2e5.7)
    normal: bool = False
    limit: bool = True  # physical limit line from a bounded_by relation
    ghost: bool = False  # the same window last week (costs a source fetch, so opt-in)


class AutoForm(BaseModel):
    """The panel shows a different form of the signal than the dataset it was asked to show,
    chosen from what the catalog knows (bead 2as.14). The original dataset is untouched."""

    transform: Literal["rate", "reframe", "rescope"]
    source_dataset: str  # what was asked for
    reason: str


class GroupRef(BaseModel):
    """The panel is one role of a panel group (bead czt.3): shown, closed and reframed together."""

    id: str
    role: str


class ChartSpec(BaseModel):
    layers: list[Layer] = Field(min_length=1)
    y: YAxis = Field(default_factory=YAxis)
    references: dict[str, Reference] = Field(default_factory=dict)
    marginal: Marginal | None = None
    signal: SignalViews | None = None  # filtered/raw data views (4ok.9)
    overlays: Overlays = Field(default_factory=Overlays)
    auto: AutoForm | None = None
    group: GroupRef | None = None
    point_size: Literal["S", "M", "L", "XL"] | None = (
        None  # the user's marker size; None = automatic
    )
    # distribution panel (histogram | ecdf | quantile_curve | ccdf | qq are toggles of one panel):
    # the question each view was drawn to answer; the title follows the active view, a view
    # without one gets a neutral title (beads ferf, uqxp)
    view_questions: dict[str, str] = Field(default_factory=dict)


class ValidationIssue(BaseModel):
    rule: str
    message: str
    severity: Literal["error", "warning"]


def auto_spec(
    dataset_id: str,
    expr: str | None = None,
    unit: str | None = None,
    unit_provenance: str | None = None,
    representation: str = "bucket_agg",
    lookup: Lookup = facts_from_name,
) -> ChartSpec:
    """Units come from the metric catalog via `lookup` (rule-only name facts by default).

    An explicit `unit` always wins, recorded with the given provenance (e.g. "provided by
    claude"); without one, the unit every metric in the expression agrees on is used, with the
    origin of the claims behind it (user, claude, source metadata, name rule, ...).
    """
    y = YAxis()
    if unit:
        y.unit = unit
        y.unit_provenance = unit_provenance
    elif expr is not None:
        inferred, why = infer_unit_with_provenance(expr, lookup)
        if inferred:
            y.unit = inferred
            y.unit_provenance = why
    mark = "heatmap" if representation == "distribution" else "line+envelope"
    return ChartSpec(layers=[Layer(mark=mark, data=dataset_id)], y=y)


def _sample_layer_issues(layer: Layer) -> list[ValidationIssue]:
    """A windowless sample has columns, not time ranges: a window would be a faked timestamp."""
    if layer.mark not in SAMPLE_MARKS:
        return [ValidationIssue(
            rule="mark_representation", severity="error",
            message=(
                f"{layer.mark} cannot draw {layer.data} (a supplied sample with no time axis): "
                f"it is drawn as {', '.join(sorted(SAMPLE_MARKS))}"
            ),
        )]  # fmt: skip
    issues = []
    if layer.windows:
        issues.append(ValidationIssue(
            rule="windows", severity="error",
            message="a supplied sample has no time axis: compare its columns, not time ranges",
        ))  # fmt: skip
    if layer.mark not in ("heatmap", "bar") and not 1 <= len(layer.columns) <= MAX_WINDOWS:
        issues.append(ValidationIssue(
            rule="windows", severity="error",
            message=f"{layer.mark} needs 1 to {MAX_WINDOWS} columns to compare",
        ))  # fmt: skip
    if layer.mark == "qq" and len(layer.columns) != 2:
        issues.append(ValidationIssue(
            rule="windows", severity="error",
            message="qq plots the quantiles of one column against another: it needs exactly 2",
        ))  # fmt: skip
    return issues


def validate(
    spec: ChartSpec,
    series_counts: dict[str, int],
    representations: dict[str, str] | None = None,
) -> list[ValidationIssue]:
    issues: list[ValidationIssue] = []
    datasets: list[str] = []
    for layer in spec.layers:
        if layer.data not in series_counts:
            if not any(i.rule == "unknown_dataset" and layer.data in i.message for i in issues):
                issues.append(
                    ValidationIssue(
                        rule="unknown_dataset",
                        severity="error",
                        message=f"dataset {layer.data} is not known; cannot count its series",
                    )
                )
        elif (
            layer.role == "main"
            and layer.mark in ("line+envelope", "spectrum", "spc")
            and layer.data not in datasets
        ):
            datasets.append(layer.data)
    reps = representations or {}
    for layer in spec.layers:
        rep = reps.get(layer.data)
        if rep == "samples":
            issues += _sample_layer_issues(layer)
            continue
        if rep is not None and (layer.mark in DISTRIBUTION_MARKS) != (rep == "distribution"):
            issues.append(ValidationIssue(
                rule="mark_representation", severity="error",
                message=(
                    f"{layer.mark} cannot draw {layer.data} ({rep}): distributions "
                    "(query_distribution) are drawn as heatmap, percentiles, histogram, ecdf, "
                    "quantile_curve or ccdf; "
                    "series datasets as lines"
                ),
            ))  # fmt: skip
        amounts = layer.bar.baseline == 0 and layer.bar.scale == "linear"
        if layer.mark == "bar" and not (amounts or layer.bar.ratio):
            issues.append(ValidationIssue(
                rule="bar_axis", severity="error",
                message=(
                    "bars encode length: for amounts the baseline is always zero and the scale "
                    "linear; ratios are drawn from 1 on a log scale "
                    f"(got baseline {layer.bar.baseline:g}, {layer.bar.scale} scale)"
                ),
            ))  # fmt: skip
        if layer.mark == "percentiles" and (
            not 1 <= len(layer.quantiles) <= MAX_QUANTILES
            or any(q not in QUANTILE_CHOICES for q in layer.quantiles)
        ):
            issues.append(ValidationIssue(
                rule="quantiles", severity="error",
                message=(
                    f"percentiles takes 1 to {MAX_QUANTILES} of "
                    f"{', '.join(f'{q:g}' for q in QUANTILE_CHOICES)}"
                ),
            ))  # fmt: skip
        if layer.mark in WINDOW_MARKS and not 1 <= len(layer.windows) <= MAX_WINDOWS:
            issues.append(ValidationIssue(
                rule="windows", severity="error",
                message=f"{layer.mark} needs 1 to {MAX_WINDOWS} time ranges to compare",
            ))  # fmt: skip
        if layer.mark == "qq" and len(layer.windows) != 2:
            issues.append(ValidationIssue(
                rule="windows", severity="error",
                message="qq plots the quantiles of one time range against another: it needs exactly 2",
            ))  # fmt: skip
        if layer.mark in DISTRIBUTION_MARKS and series_counts.get(layer.data, 0) > FACET_BUDGET:
            issues.append(ValidationIssue(
                rule="series_budget", severity="error",
                message=(
                    f"{series_counts[layer.data]} series would be {series_counts[layer.data]} "
                    f"small multiples; at most {FACET_BUDGET}: group by fewer labels (by=[...])"
                ),
            ))  # fmt: skip
    tops = {layer.data: layer.top for layer in spec.layers if layer.top and layer.role == "main"}
    # a cut layer draws its kept lines and one "others" band (14y)
    total = sum(len(tops[d]["keep"]) + 1 if d in tops else series_counts[d] for d in datasets)
    if total > LINE_SERIES_BUDGET:
        issues.append(
            ValidationIssue(
                rule="series_budget",
                severity="error",
                message=(
                    f"chart has {total} line series across {', '.join(datasets)}; line charts "
                    f"allow at most {LINE_SERIES_BUDGET}; aggregate across series (e.g. sum by / "
                    "avg by a coarser label) or filter to the series that answer the question; "
                    "for many members of one metric (pods, nodes) use fleet(dataset) and "
                    'show(dataset, question, mark="fleet"): group band + outliers.'
                ),
            )
        )
    # caller-supplied samples have no metric, so there is no catalog to supply a unit
    drawn_from_source = any(reps.get(layer.data) != "samples" for layer in spec.layers)
    if spec.y.unit is None and drawn_from_source:
        issues.append(
            ValidationIssue(
                rule="units",
                severity="warning",
                message="y-axis unit unknown; pass unit to label the axis",
            )
        )
    return issues
