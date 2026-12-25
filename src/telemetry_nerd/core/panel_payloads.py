"""Panel data payloads computed in the compute process (spec 1.3): the marginal, signal and
normal-range layers of a panel, over a request's inputs. The daemon builds the rest."""

from __future__ import annotations

from dataclasses import asdict, dataclass

import polars as pl

from telemetry_nerd.analysis.filters import removed_table
from telemetry_nerd.analysis.marginal import (
    SAMPLE_N_MIN,
    histogram_of,
    pooled_window,
    sample_bins,
    step_values,
)
from telemetry_nerd.analysis.profile import band_at
from telemetry_nerd.analysis.profile_reference import hourly_means
from telemetry_nerd.analysis.resample import lod
from telemetry_nerd.charts.spec import ChartSpec
from telemetry_nerd.model.bucket_state import State
from telemetry_nerd.model.distribution import DIST_N_MIN
from telemetry_nerd.model.time import TimeRange, format_duration


@dataclass(frozen=True)
class Panel:
    """A workspace panel as the daemon sends it (`panel.filter`)."""

    id: str
    question: str
    status: str
    spec: dict
    dataset_ids: list[str]
    created_at_ms: int
    answered_by: str | None = None
    closed: bool = False

    def to_dict(self) -> dict:
        return asdict(self)


# worst first: what a reader most needs to see when the rug has room for only a few series
_WORST_FIRST = (State.UNKNOWN, State.EMPTY, State.PARTIAL, State.ABSENT)


def series_payload(table, labels: dict[str, dict], interval=None) -> list[dict]:
    """Per series: ts, avg, min, max, count; plus the declared lo/hi when `interval` (the
    dataset's INTERVAL_SCHEMA rows, in the same order as `table`) is given."""
    df = pl.DataFrame(table)
    names = ["ts_ms", "avg", "min", "max", "count"]
    if interval is not None:
        iv = pl.DataFrame(interval)
        if iv.select("series_id", "ts_ms").to_dicts() != df.select("series_id", "ts_ms").to_dicts():
            raise ValueError("the declared interval does not line up with the dataset rows")
        df = df.with_columns(lo=iv["lo"], hi=iv["hi"])
        names += ["lo", "hi"]
    out = []
    for (sid,), group in df.group_by("series_id", maintain_order=True):
        cols = {c: group[c].to_list() for c in names}
        cols["ts"] = cols.pop("ts_ms")
        out.append({"id": sid, "labels": labels.get(sid, {}), **cols})
    return out


def marginal_payload(datasets, spec: ChartSpec, meta) -> dict | None:
    m = spec.marginal
    ref = spec.references.get(m.reference) if m else None
    if m is None or ref is None:
        return None
    head = {
        "reference": {
            "mode": ref.mode,
            "label": ref.label,
            "start_ms": ref.start_ms,
            "end_ms": ref.end_ms,
        },
        "author": m.author,
        "reason": m.reason,
    }
    if ref.dist and ref.dist_current:
        wins = []
        for did, label in ((ref.dist_current, "now"), (ref.dist, ref.label)):
            dm, dist = datasets.get_distribution(did)
            w = pooled_window(dist.rows, dist.columns, dm.step_ms,
                              dm.start_ms - dm.step_ms, dm.end_ms)  # fmt: skip
            wins.append(
                {
                    "label": label,
                    "start_ms": dm.start_ms,
                    "end_ms": dm.end_ms,
                    "n": 0.0,
                    "columns": 0,
                    "lo": [],
                    "hi": [],
                    "c": [],
                    **(w or {}),
                }
            )
        k = max(w.get("series", 1) for w in wins)
        what = f"observations (requests) of {meta.histogram['selector']}" + (
            f", {k} series summed" if k > 1 else ""
        )
        return {
            "basis": "distribution",
            "what": what,
            "n_min": DIST_N_MIN,
            "windows": wins,
            "excluded": [0, 0],
            **head,
        }
    _, cur = datasets.get(meta.id)
    rmeta, rres = datasets.get(ref.series)
    if ref.mode == "profile":
        return _profile_marginal(cur, rres, meta, ref, head)
    cv, cx, k = step_values(cur.buckets, meta.representation, meta.n_min)
    rv, rx, _ = step_values(rres.buckets, rmeta.representation, rmeta.n_min)
    edges = sample_bins(cv, rv)
    lo, hi = [a for a, _ in edges], [b for _, b in edges]
    step = format_duration(meta.step_ms)
    kind = (
        f"p{meta.quantile * 100:g} values per {step} step (n ≥ {meta.n_min} only): "
        "a distribution of percentile values, not of requests"
        if meta.representation == "quantile"
        else f"per-step values ({step} means of scrape samples): scrape samples, not requests"
    )
    what = kind + (f"; {k} series pooled" if k > 1 else "")
    wins = [{"label": label, "start_ms": s, "end_ms": e, "n": float(len(v)), "columns": len(v),
             "lo": lo, "hi": hi, "c": histogram_of(v, edges)}
            for label, s, e, v in (("now", meta.start_ms, meta.end_ms, cv),
                                   (ref.label, ref.start_ms, ref.end_ms, rv))]  # fmt: skip
    return {
        "basis": "samples",
        "what": what,
        "n_min": SAMPLE_N_MIN,
        "windows": wins,
        "excluded": [cx, rx],
        **head,
    }


def _profile_marginal(cur, rres, meta, ref, head: dict) -> dict:
    """Marginal against the operating profile: the window's hourly means vs the profile's hourly
    values for the same series and seasonal buckets (bead 2as.22). Hours, not scrape samples."""
    now_df, dropped = hourly_means(cur.buckets, meta.step_ms)
    series = now_df["series_id"].unique()
    cv = now_df["avg"].to_list()
    rv, _, _ = step_values(rres.buckets, "bucket_agg", None)
    edges = sample_bins(cv, rv)
    lo, hi = [a for a, _ in edges], [b for _, b in edges]
    what = "hourly means of scrape samples (whole hours only)" + (
        f"; {len(series)} series pooled" if len(series) > 1 else ""
    )
    if dropped:
        what += f"; {dropped} buckets in partial hours left out"
    wins = [
        {"label": label, "start_ms": s, "end_ms": e, "n": float(len(v)), "columns": len(v),
         "lo": lo, "hi": hi, "c": histogram_of(v, edges)}
        for label, s, e, v in (("now (hourly)", meta.start_ms, meta.end_ms, cv),
                               (ref.label, ref.start_ms, ref.end_ms, rv))
    ]  # fmt: skip
    return {
        "basis": "samples",
        "what": what,
        "n_min": SAMPLE_N_MIN,
        "windows": wins,
        "excluded": [dropped, 0],
        **head,
    }


def signal_payload(datasets, panel: Panel, meta, width_px: int, labels) -> dict:
    """raw / removed / filter info for a panel drawn from filter() (bead 4ok.9)."""
    sig = panel.spec.get("signal")
    if not sig or len(panel.dataset_ids) < 2 or not meta.derived:
        return {}
    raw_meta, raw = datasets.get(panel.dataset_ids[1])
    rng = TimeRange(meta.start_ms, meta.end_ms)
    raw_t, _ = lod(raw.buckets, meta.step_ms, rng, width_px, raw_meta.merge_kind)
    out = {
        "raw": series_payload(raw_t, labels),
        "filter": {
            **sig,
            "edges": meta.derived.get("edges", {}),
            "period_ms": meta.derived["period_ms"],
            "period_hi_ms": meta.derived.get("period_hi_ms"),
        },
    }
    if meta.derived["op"] != "lowpass":
        _, filt = datasets.get(panel.dataset_ids[0])
        # raw - filtered of a filterable kind is a level of that kind (signal_ops.FILTERABLE)
        removed_t = removed_table(raw.buckets, filt.buckets)
        removed, _ = lod(removed_t, meta.step_ms, rng, width_px, raw_meta.merge_kind)
        out["removed"] = series_payload(removed, labels)
    return out


def _plain(labels: dict) -> dict:
    return {k: v for k, v in labels.items() if k != "__name__"}


def normal_payload(profile, series: list[dict], step_ms: int, window: str) -> dict:
    """Seasonal normal band per drawn series from the operating profile (bead 2as.11).

    Each bucket is compared with the same hour of the profile's period (hour of week); a profile
    without a seasonal pattern gives a flat band at its pooled range. Series are matched to
    profile series by labels (ignoring __name__, which a rate drops)."""
    if profile is None:
        return {
            "available": False,
            "reason": "the operating profile is not computed yet or the expression has none",
        }
    by_labels = {tuple(sorted(_plain(p.labels).items())): p for p in profile.series}
    bands: dict[str, dict] = {}
    unmatched: list[str] = []
    seasonal_any = False
    for s in series:
        if s.get("summary"):  # the "others" band has no profile of its own (series_cut.NO_NORMAL)
            continue
        p = by_labels.get(tuple(sorted(_plain(s["labels"]).items())))
        if p is None:
            unmatched.append(s["id"])
            continue
        if p.seasonal is not None:
            seasonal_any = True
            lo, hi = [], []
            for ts in s["ts"]:
                b = band_at(p.seasonal, ts - step_ms)
                lo.append(b.lo)
                hi.append(b.hi)
        else:
            r = p.range
            flo, fhi = (r.envelope_lo, r.envelope_hi) if profile.extremes else (r.p005, r.p995)
            lo, hi = [flo] * len(s["ts"]), [fhi] * len(s["ts"])
        bands[s["id"]] = {"ts": s["ts"], "lo": lo, "hi": hi}
    if not bands:
        return {
            "available": False,
            "reason": "no drawn series matches a profiled series (the profile covers other labels)",
        }
    kind = "same hour of week" if seasonal_any else "flat: no seasonal pattern found"
    return {
        "available": True,
        "label": f"normal range ({window}, {kind})",
        "stale": profile.stale,
        "series": bands,
        "unmatched": unmatched,
    }
