"""T1 operating profiles (spec §4.2; bead 2as.7), compute side: the profile as the daemon sends
it, its hourly history, and the seasonal shapes, counts and reference rows derived from it.

Statistics live in `analysis.profile`. The daemon decides what is profiled, from where and when.
Design notes: docs/superpowers/specs/2026-10-01-operating-profile-design.md.
"""

from __future__ import annotations

import logging
import re
from dataclasses import dataclass

import numpy as np
import orjson
import polars as pl

from telemetry_nerd.analysis.exprkind import (
    events_per_step,
    range_windows_ms,
)
from telemetry_nerd.analysis.profile import (
    DAY_HOURS,
    WEEK_HOURS,
    Kind,
    ProfileStats,
    Seasonal,
    seasonal_profile,
)
from telemetry_nerd.analysis.profile_reference import describe, hourly_means, matched_hours
from telemetry_nerd.model.series import BUCKET_SCHEMA, FetchResult, conform
from telemetry_nerd.model.time import format_duration

log = logging.getLogger(__name__)


_METRIC = re.compile(r"^\s*([a-zA-Z_:][a-zA-Z0-9_:]*)\s*(\{|$)")
_BARE_NAME = re.compile(r"^\s*[a-zA-Z_:][a-zA-Z0-9_:]*\s*$")
#: rate-like calls over a plain selector: their window only sets the averaging, so it can be
#: widened to the profile step without changing what the value means
_RATE_CALL = re.compile(r"\b(rate|irate|deriv)\s*\(\s*([^()\[\]]*?)\s*\[\s*([0-9a-z]+)\s*\]\s*\)")


#: ES form -> profile Kind. rate/field_rate/sum are already per-second rates from the adapter's
#: date_histogram bucketing (like a PromQL rate()); stats is a mean per step (like a plain gauge
#: selector); percentile stays a per-step quantile. histogram/range have no single operating
#: range (see profile_target's equivalent histogram refusal).
_ES_KIND: dict[str, Kind] = {
    "rate": "rate",
    "field_rate": "rate",
    "sum": "rate",
    "stats": "level",
    "percentile": "quantile",
}


class OperatingProfile(ProfileStats):
    id: str
    source: str  # the source the user looks at
    profiled_from: str  # the source actually queried (the paired profile source if live)
    expr: str  # profiled expression
    rate_window_ms: int | None
    window_ms: int
    computed_at_ms: int
    #: computed on read: older than the refresh interval (a refresh is due or failing)
    stale: bool = False

    def summary(self, max_series: int = 12) -> dict:
        """Compact form for Claude: no bucket arrays."""
        out = {
            "id": self.id,
            "expr": self.expr,
            "kind": self.kind,
            "source": self.source,
            "profiled_from": self.profiled_from,
            "window": format_duration(self.window_ms),
            "timezone": self.tz,
            "step": format_duration(self.step_ms),
            "rate_window": format_duration(self.rate_window_ms) if self.rate_window_ms else None,
            "computed_at_ms": self.computed_at_ms,
            "stale": self.stale,
            "pooled": self.pooled.model_dump(),
            "series_total": self.series_total,
            "caveats": self.caveats,
            "series": [],
        }
        for s in self.series[:max_series]:
            row: dict = {
                "labels": s.labels,
                "n": s.n,
                "coverage": round(s.coverage, 3),
                "history": format_duration(s.history_ms) if s.history_ms else None,
                "range": s.range.model_dump(exclude={"n"}),
                "caveats": s.caveats,
            }
            if s.seasonal is not None:
                full = [b for b in s.seasonal.buckets if b.level is not None]
                peak = max(full, key=lambda b: b.level or 0.0)
                trough = min(full, key=lambda b: b.level or 0.0)
                widths = sorted((b.hi or 0.0) - (b.lo or 0.0) for b in full)
                row["seasonal"] = {
                    "period": s.seasonal.period,
                    "tz": s.seasonal.tz,
                    "amplitude": s.seasonal.amplitude,
                    "peak_bucket": peak.i,
                    "trough_bucket": trough.i,
                    "median_band_width": widths[len(widths) // 2],
                    "band_coverage": s.seasonal.band_coverage,
                    "scores": s.seasonal.scores,
                    "sparse_buckets": s.seasonal.sparse_buckets,
                }
            out["series"].append(row)
        return out


@dataclass(frozen=True)
class SeasonalShapes:
    """Per-series seasonal profiles re-estimated from the profile's hourly history with an
    excluded span (the data about to be judged) removed: never judge data with a centre
    computed from it."""

    profile_id: str
    computed_at_ms: int
    expr: str
    history_ms: int
    excluded_hours: int
    series: list[tuple[dict, Seasonal]]  # (labels, seasonal), period != none

    def for_labels(self, labels: dict) -> Seasonal | None:
        for lb, s in self.series:
            if lb == labels:
                return s
        return self.series[0][1] if len(self.series) == 1 else None

    @staticmethod
    def cycle_s(s: Seasonal) -> float:
        return {"hour_of_day": DAY_HOURS, "hour_of_week": WEEK_HOURS}.get(s.period, 0) * 3600.0


@dataclass(frozen=True)
class ProfileCounts:
    """Per-series event counts per profile step from the profile's history, an excluded span
    (the data about to be judged) removed: the departure test's clean spread (mfox). Only for a
    profiled rate whose window covers its step (each value counts all of the step's events)."""

    profile_id: str
    computed_at_ms: int
    expr: str
    step_ms: int
    excluded_steps: int
    series: list[tuple[dict, np.ndarray, np.ndarray]]  # (labels, ts_ms, events per step)

    def for_labels(self, labels: dict) -> tuple[np.ndarray, np.ndarray] | None:
        for lb, ts, ev in self.series:
            if lb == labels:
                return ts, ev
        return (self.series[0][1], self.series[0][2]) if len(self.series) == 1 else None


Hourly = tuple[pl.DataFrame, dict[str, dict], pl.DataFrame]


def hourly_of(got: FetchResult) -> Hourly | None:
    """A cached hourly history as the profile reads it: finite values only, {series_id: labels},
    and the series table. None when it is empty."""
    df = got.buckets
    assert isinstance(df, pl.DataFrame)
    if df.height == 0:
        return None
    df = df.filter(pl.col("count") > 0).with_columns(pl.col("avg").fill_nan(None))
    df = df.drop_nulls("avg")
    labels = {
        sid: orjson.loads(lab)
        for sid, lab in zip(
            got.series["series_id"].to_list(), got.series["labels"].to_list(), strict=True
        )
    }
    return df, labels, got.series


def seasonal_wanted(p: OperatingProfile) -> bool:
    return any(s.seasonal and s.seasonal.period != "none" for s in p.series)


def seasonal_shapes(
    p: OperatingProfile, hourly: Hourly, start_ms: int, end_ms: int
) -> SeasonalShapes | None:
    """The profile's seasonal models re-fitted from its hourly history without the hours that
    overlap [start_ms, end_ms] (ProfileService.seasonal_excluding without the store)."""
    df, labels, _ = hourly
    # bucket ts = END of its hour: the hour (ts - step, ts] overlaps (start, end]
    keep = (pl.col("ts_ms") <= start_ms) | (pl.col("ts_ms") - p.step_ms >= end_ms)
    excluded = df.filter(~keep)["ts_ms"].n_unique()
    df = df.filter(keep)
    wanted = {s.series_id for s in p.series if s.seasonal and s.seasonal.period != "none"}
    out = []
    for (sid,), g in df.sort("ts_ms", maintain_order=True).group_by(
        "series_id", maintain_order=True
    ):
        if sid not in wanted:
            continue
        ts = g["ts_ms"].to_numpy()
        seas = seasonal_profile(ts - p.step_ms, g["avg"].to_numpy(), tz=p.tz)
        if seas is not None and seas.period != "none":
            out.append((labels.get(sid, {}), seas))
    if not out:
        return None
    return SeasonalShapes(
        p.id, p.computed_at_ms, p.expr, p.end_ms - p.start_ms + p.step_ms, excluded, out
    )


def counts_apply(p: OperatingProfile) -> bool:
    """A profiled rate over a window covering its step: each value counts the step's events."""
    if p.kind != "rate":
        return False
    windows = set(range_windows_ms(p.expr))
    scale = events_per_step(p.expr, p.step_ms)
    return scale is not None and len(windows) == 1 and min(windows) >= p.step_ms


def profile_counts(
    p: OperatingProfile, hourly: Hourly, start_ms: int, end_ms: int
) -> ProfileCounts | None:
    """The profile's events per step without the steps overlapping [start_ms, end_ms]."""
    windows = set(range_windows_ms(p.expr))
    scale = events_per_step(p.expr, p.step_ms)
    assert scale is not None
    df, labels, _ = hourly
    # bucket ts = END of its step, whose window reaches back `w`: keep the ones whose
    # window misses (start, end]
    w = max(windows)
    keep = (pl.col("ts_ms") <= start_ms) | (pl.col("ts_ms") - w >= end_ms)
    excluded = df.filter(~keep)["ts_ms"].n_unique()
    out = []
    for (sid,), g in (
        df.filter(keep)
        .sort("ts_ms", maintain_order=True)
        .group_by("series_id", maintain_order=True)
    ):
        ev = np.clip(g["avg"].to_numpy().astype(float) * scale, 0.0, None)
        out.append((labels.get(sid, {}), g["ts_ms"].to_numpy().astype(np.int64), ev))
    if not out:
        return None
    return ProfileCounts(p.id, p.computed_at_ms, p.expr, p.step_ms, excluded, out)


def profile_reference_rows(
    meta, cur: FetchResult, profile: OperatingProfile, hourly: Hourly | None
) -> tuple[FetchResult, str]:
    """The panel's normal (bead 2as.22): the operating profile's hourly values for the same
    series, in the same seasonal buckets the window covers, and their label. The compute half of
    a profile reference (spec 2.7 profile.reference); the daemon stores the rows."""
    now_df, _ = hourly_means(cur.buckets, meta.step_ms)  # also refuses a coarse step
    if hourly is None:
        raise ValueError("the profile's hourly history is no longer cached: refresh the profile")
    ref_df, labels, series_tbl = hourly
    mine = {
        tuple(sorted((k, v) for k, v in orjson.loads(s).items() if k != "__name__"))
        for s in cur.series["labels"].to_list()
    }
    keep = {
        sid
        for sid, lab in labels.items()
        if tuple(sorted((k, v) for k, v in lab.items() if k != "__name__")) in mine
    }
    if not keep:
        raise ValueError("the profile covers other series than this panel shows")
    by_sid = {s.series_id: s for s in profile.series}
    now_hours = now_df["hour_ms"].unique().to_numpy()
    pieces, periods = [], set()
    for sid in sorted(keep):
        g = ref_df.filter(pl.col("series_id") == sid)
        seas = by_sid[sid].seasonal if sid in by_sid else None
        period = seas.period if seas else "none"
        periods.add(period)
        hours = g["ts_ms"].to_numpy() - profile.step_ms
        mask = matched_hours(now_hours, hours, period, profile.tz)  # type: ignore[arg-type]
        pieces.append(g.filter(pl.Series(mask)))
    rows = pl.concat(pieces).sort("series_id", "ts_ms")
    if rows.height == 0:
        raise ValueError("the profile has no hours matching this window's time of day/week")
    shown = "none" if periods == {"none"} else next(iter(periods - {"none"}))
    window = format_duration(profile.rate_window_ms) if profile.rate_window_ms else None
    label = describe(shown, profile.window_ms / 86_400_000, profile.tz, window)  # type: ignore[arg-type]
    result = FetchResult(
        conform(rows, BUCKET_SCHEMA),
        series_tbl.filter(pl.col("series_id").is_in(sorted(keep))),
    )
    return result, label
