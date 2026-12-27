"""A binding role's plan (`RolePlan`, as the daemon plans it for show_binding / binding_verdict,
bead czt.3) and the natural bound of a role's axis. The daemon plans; `verdict.judge` reads."""

from __future__ import annotations

import math
import re
from collections.abc import Mapping
from dataclasses import dataclass

import numpy as np
import polars as pl

from telemetry_nerd.analysis import born_counters
from telemetry_nerd.analysis.fraction import wilson
from telemetry_nerd.model import jsontext
from telemetry_nerd.model.series import BUCKET_SCHEMA, FetchResult

#: a distribution with more members than this is merged (histograms merge exactly) into one
#: the Wilson interval drawn around an error ratio

_HINT_WINDOW = re.compile(r"\[5m\]")
_LABEL = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")


@dataclass(frozen=True)
class RolePlan:
    role: str
    metric: str
    #: rate | error_ratio | errors | distribution | mean | value | utilization | saturation |
    #: concurrency
    form: str
    question: str
    expr: str | None = None  # line forms
    selector: str | None = None  # distribution: the histogram selector
    by: tuple[str, ...] = ()  # distribution: members
    num: str | None = None  # error_ratio: errors per second
    den: str | None = None  # error_ratio: requests per second
    notes: tuple[str, ...] = ()
    #: the role cannot be drawn as asked (e.g. an error split with no known status label)
    unresolved: str | None = None
    unit: str | None = None
    bounds: tuple[float, float] | None = None  # natural axis the role itself implies


def matcher_text(matchers: Mapping[str, str]) -> str:
    for k in matchers:
        if not _LABEL.match(k):
            raise ValueError(f"matchers: {k!r} is not a label name")
    return ",".join(f"{k}={jsontext.ascii_compact(v)}" for k, v in sorted(matchers.items()))


def sel(name: str, matchers: Mapping[str, str], extra: str | None = None) -> str:
    inner = ",".join(p for p in (matcher_text(matchers), extra or "") if p)
    return f"{name}{{{inner}}}" if inner else name


def natural_bound(lo: float, hi: float, expr: str) -> float | None:
    """The natural upper bound of a utilization whose values span [lo, hi]: 1 for a share, 100
    for a percentage (by its expression), None when the data do not agree with either."""
    if lo < -0.01:
        return None
    if hi <= 1.05:
        return 1.0
    if hi <= 105 and ("percent" in expr or "100" in expr):
        return 100.0
    return None


def _born_fill(
    num_vals: dict[tuple[str, int], float],
    num_rows: dict[str, list[int]],
    den: FetchResult,
    den_labels: dict[str, str],
) -> int:
    """Read each member's error series as born on its first event (`born_counters.fill_absent`,
    as analyze reads it): zeros into `num_vals` at the steps before its first row and after its
    last where its requests (the live sibling) report. Steps inside its lifetime without a value
    stay gaps. Returns the member-steps filled."""
    alive: dict[str, list[int]] = {}
    for row in den.buckets.to_dicts():
        if row["avg"] is not None and math.isfinite(row["avg"]):
            alive.setdefault(den_labels[row["series_id"]], []).append(row["ts_ms"])
    filled = 0
    for lab, ts in num_rows.items():
        if lab not in alive:
            continue
        t = np.unique(np.array(ts, dtype=np.int64))
        f = born_counters.fill_absent(t, np.zeros(t.size), np.unique(alive[lab]))
        for x in [*f.ts[: f.lead].tolist(), *f.ts[f.ts.size - f.trail :].tolist()]:
            num_vals[(lab, int(x))] = 0.0
        filled += f.lead + f.trail
    return filled


def error_ratio(num: FetchResult, den: FetchResult, step_ms: int) -> tuple[FetchResult, list[str]]:
    """errors / requests per member and step with a Wilson interval (lo/hi columns).

    Counts are the mean per-second rate times the step (`n = rate x step`), so the interval is the
    sampling uncertainty of a share of that many requests. A step with no requests has no share
    (left out, never 0). A member whose error series is absent entirely reads as 0 errors
    (disclosed; error counters usually appear only after the first error), and so do the steps
    before its error series' first point and after its last (`_born_fill`). A step with no error
    value between observed points is lost data: excluded from numerator and denominator,
    disclosed."""
    step_s = step_ms / 1000

    def by_labels(r: FetchResult) -> tuple[dict[str, str], dict[str, str]]:
        labels = {row["series_id"]: row["labels"] for row in r.series.to_dicts()}
        return labels, {v: k for k, v in labels.items()}

    num_labels, num_ids = by_labels(num)
    den_labels, _ = by_labels(den)
    num_vals: dict[tuple[str, int], float] = {}
    num_rows: dict[str, list[int]] = {}
    for row in num.buckets.to_dicts():
        lab = num_labels[row["series_id"]]
        num_rows.setdefault(lab, []).append(row["ts_ms"])
        if row["avg"] is not None and math.isfinite(row["avg"]):
            num_vals[(lab, row["ts_ms"])] = row["avg"]
    born = _born_fill(num_vals, num_rows, den, den_labels)
    cols: dict[str, list] = {c: [] for c in ("ts_ms", "series_id", "avg", "min", "max", "count")}
    cols["lo"], cols["hi"] = [], []
    absent: set[str] = set()
    clipped = 0
    gap_steps = 0
    for row in den.buckets.to_dicts():
        rate = row["avg"]
        if rate is None or not math.isfinite(rate) or rate <= 0:
            continue
        lab = den_labels[row["series_id"]]
        n = rate * step_s
        if lab not in num_ids:
            absent.add(lab)
        k = num_vals.get((lab, row["ts_ms"]))
        if k is None:
            if lab in num_ids:  # the series exists but has no value here: lost data, not 0
                gap_steps += 1
                continue
            k = 0.0  # no error series at all for this member: 0, disclosed in the notes below
        if k < 0:
            k = 0.0
        k *= step_s
        if k > n:
            clipped += 1
            k = n
        p = k / n
        lo, hi = wilson(k, n)
        lo, hi = min(lo, p), max(hi, p)  # float noise at p = 0 or 1
        for c, v in (
            ("ts_ms", row["ts_ms"]), ("series_id", row["series_id"]), ("avg", p), ("min", p),
            ("max", p), ("count", row["count"]), ("lo", lo), ("hi", hi),
        ):  # fmt: skip
            cols[c].append(v)
    schema = pl.Schema({**BUCKET_SCHEMA, "lo": pl.Float64, "hi": pl.Float64})
    notes: list[str] = []
    if absent:
        notes.append(
            f"{len(absent)} member(s) report no error series: counted as 0 errors at steps "
            "where their requests report ("
            + ", ".join(sorted(absent)[:3])
            + (f" (+{len(absent) - 3})" if len(absent) > 3 else "")
            + "; measurement-system assumption: error counters are born on their first "
            "error, born_counters)"
        )
    if born:
        notes.append(
            f"error series born inside the window: {born} member-steps before its first point "
            "or after its last counted as 0 errors where requests report (measurement-system "
            "assumption: born on the first error, as analyze reads it, born_counters)"
        )
    if gap_steps:
        notes.append(
            f"error series has no value at {gap_steps} member-steps: excluded, not counted as 0"
        )
    if clipped:
        notes.append(
            f"{clipped} step(s) had more errors than requests (rates sampled apart): clipped to 1"
        )
    if not cols["ts_ms"]:
        notes.append("no step had any requests: there is no error share to draw")
    used = set(cols["series_id"])
    series = den.series.filter(pl.col("series_id").is_in(list(used)))
    return FetchResult(pl.DataFrame(cols, schema=schema), series), notes
