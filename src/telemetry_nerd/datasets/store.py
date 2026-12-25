"""Dataset metadata and lineage as the compute side reads them: `DatasetMeta` (what the daemon
sends for a request's inputs and their ancestors), `Lineage` (what a tier-2 output records) and
the stored table schemas. The Rust daemon owns the DuckDB store itself."""

from __future__ import annotations

import re
from dataclasses import asdict, dataclass, field

import polars as pl

from telemetry_nerd.analysis.mergekind import MergeKind, merge_kind
from telemetry_nerd.model.calendar import CalendarStep, calendar_slots, calendar_step_of_label

# the code node of data the caller supplied inline (core.inline_series): no source behind it
SUPPLIED_NODE = "inline"
#: representation of a tabular dataset: any columns, no series, no time grid (bead p38i)
TABLE = "table"
#: the `source` of an imported table and of everything computed from one alone: never the name
#: of a telemetry source, so nothing reads it as evidence about one
TABLE_SOURCE = "table"
_TABLE_ID = re.compile(r"^[A-Za-z0-9_-]{1,64}$")


@dataclass(frozen=True)
class DatasetMeta:
    id: str
    source: str
    expr: str
    start_ms: int
    end_ms: int
    step_ms: int
    resolution_ms: int
    representation: str = "bucket_agg"
    created_at_ms: int = 0
    partial: int = 0  # incomplete source cells dropped while fetching
    quantile: float | None = None  # q of a quantile dataset
    n_min: int | None = None  # observations per bucket for a meaningful quantile
    scheme: dict | None = None  # bucket scheme of a distribution dataset
    histogram: dict | None = None  # {"selector", "by"}: the histogram a distribution came from
    source_caveats: list[str] = field(default_factory=list)  # conversion caveats from the source
    derived: dict | None = None  # filter() output: {op, from, label, reason, period_ms, ...}
    failed_spans: list[list] = field(default_factory=list)  # [[a, b, reason]] fetch failures
    # [member, start_ms, end_ms, reporting, total] spans an aggregate's members were silent in
    # (model.member_gaps.MemberGap.to_row); empty also when the companion query was not run
    member_gaps: list[list] = field(default_factory=list)
    # source semantics that shape how values read, recorded at query time (the dataset is a
    # snapshot; the source may be reconfigured): {"post_gap_increase_spike": True}
    semantics_flags: dict = field(default_factory=dict)
    # ids of series a staleness marker ended (FetchResult.stale_ended); None = not determinable
    stale_ended_series: list[str] | None = None
    # [series id, ts_ms] of buckets that held a counter reset (FetchResult.reset_cells)
    reset_cells: list[list] | None = None
    # Tier-2 code outputs (spec §5.2). Lineage: the producing code node and the input datasets.
    producer: dict | None = None  # {"kind": "code", "node", "output", "description"}
    parents: list[str] = field(default_factory=list)
    unit: str | None = None  # declared by the producer; None = look it up in the catalog
    # declared uncertainty: {"method", "level"} with lo/hi per row, or {"exact": True};
    # None = undeclared (a code output then carries the no_uncertainty caveat)
    uncertainty: dict | None = None
    fit: dict | None = None  # representation "estimate": {model, method, params, ...}
    #: the language `expr` is written in, so show, notes and analysis never re-parse an
    #: Elasticsearch expr as PromQL (even after the source is disconnected)
    query_language: str = "promql"
    #: the calendar cadence ("1mo", "1q", "1y") the buckets follow; None = fixed `step_ms`.
    #: `step_ms` then only widens each point: coverage is judged on the calendar slots
    calendar_step: str | None = None
    #: how `resolution_ms` was chosen for this query on a source whose jobs have different
    #: series intervals (core.series_interval; bead iui2); None: the source's, no choice made
    series_interval: dict | None = None
    #: representation "table" (an imported file or a code node's tn.put_table; bead p38i):
    #: {name, columns: [{name, type}], rows, key, intervals, exact, time_column, origin?}
    table: dict | None = None

    @property
    def calendar(self) -> CalendarStep | None:
        return None if self.calendar_step is None else calendar_step_of_label(self.calendar_step)

    @property
    def coverage_by_presence(self) -> bool:
        """Whether bucket_state judges a bucket by holding a value, not by its sample count: a
        quantile has no counts, a calendar step is no multiple of `step_ms`, and supplied data has
        no samples behind its values."""
        return self.representation == "quantile" or self.calendar_step is not None or self.supplied

    @property
    def supplied(self) -> bool:
        """Data the caller supplied (plot_data, plot_csv), or a filter of it: no source semantics,
        so its coverage is what the caller stated (n and missing per series), nothing more."""
        return self.code_node == SUPPLIED_NODE

    @property
    def slots(self) -> list[int]:
        """Bucket end times of the dataset's grid: calendar slots, else `step_ms` apart from
        `start_ms` (caller data is anchored at its first stamp, not at the epoch)."""
        if self.calendar:
            return calendar_slots(self.start_ms, self.end_ms, self.calendar)
        return list(range(self.start_ms, self.end_ms + 1, self.step_ms))

    def to_dict(self) -> dict:
        return asdict(self)

    @property
    def merge_kind(self) -> MergeKind:
        """How this dataset's buckets combine across time. Code outputs and non-PromQL sources
        have no expression to classify: they keep the sample mean (count-weighted)."""
        if self.representation == "quantile":
            return "quantile"
        if self.code_node is not None or self.query_language != "promql":
            return "sample_mean"
        return merge_kind(self.expr, self.step_ms, self.resolution_ms)

    @property
    def code_node(self) -> str | None:
        """The code node that produced this dataset (directly, or through a filter of a code
        output), or None for data fetched from a source. A code output is fixed data: its
        `expr` names the output, not a query, so nothing may re-fetch it from `source`."""
        if self.producer and self.producer.get("kind") == "code":
            return self.producer.get("node")
        return None


# the expression of a code output as stored (exchange: f"code:{node}/{name}"); never PromQL


@dataclass(frozen=True)
class Lineage:
    """Provenance and declared semantics of a derived dataset (tier-2 code outputs)."""

    producer: dict
    parents: tuple[str, ...] = ()
    unit: str | None = None
    uncertainty: dict | None = None
    fit: dict | None = None
    caveats: tuple[str, ...] = ()

    def fields(self) -> dict:
        return {
            "producer": dict(self.producer),
            "parents": list(self.parents),
            "unit": self.unit,
            "uncertainty": dict(self.uncertainty) if self.uncertainty else None,
            "fit": self.fit,
        }


def _union(*groups) -> list[str]:
    return list(dict.fromkeys(c for g in groups for c in g))


INTERVAL_SCHEMA = pl.Schema(
    {"ts_ms": pl.Int64, "series_id": pl.String, "lo": pl.Float64, "hi": pl.Float64}
)


def _cited_precision(value: float) -> float:
    """Half a unit in the last significant digit `value` was written with (as repr prints it)."""
    text = repr(abs(value))
    if "e" in text or "inf" in text or "nan" in text:
        return 0.0
    whole, _, frac = text.partition(".")
    frac = frac.rstrip("0")
    if frac:
        return 0.5 * 10.0 ** -len(frac)
    return 0.5 * 10.0 ** (len(whole) - len(whole.rstrip("0")))


cited_precision = _cited_precision
