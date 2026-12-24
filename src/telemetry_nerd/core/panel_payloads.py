"""Panel data payloads: what the UI needs to draw a panel, built from stored datasets.

Pure functions over datasets and panel specs (no I/O beyond reading datasets)."""

from __future__ import annotations

import json
import math

import polars as pl

from telemetry_nerd.analysis.distlod import (
    FACET_HEIGHT_MULTI,
    FACET_HEIGHT_SINGLE,
    HIST_PX_PER_BAR,
    PX_PER_COLUMN,
    PX_PER_ROW,
    merge_values,
    rebucket_time,
    window_histogram,
)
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
from telemetry_nerd.analysis.quantiles import column_quantiles
from telemetry_nerd.analysis.resample import lod
from telemetry_nerd.charts.indexed import shifted, window_baselines
from telemetry_nerd.charts.series_cut import OTHERS_BASELINE, fold
from telemetry_nerd.charts.spec import ChartSpec
from telemetry_nerd.model.bucket_state import State, coarsen, compute, grid
from telemetry_nerd.model.distribution import DIST_N_MIN, QUANTILE_CHOICES
from telemetry_nerd.model.time import TimeRange, format_duration, iso
from telemetry_nerd.workspace.store import Panel

# worst first: what a reader most needs to see when the rug has room for only a few series
_WORST_FIRST = (State.UNKNOWN, State.EMPTY, State.PARTIAL, State.ABSENT)
RUG_SERIES_CAP = 5


def _worst_rank(states: list[int]) -> int:
    present = set(states)
    return next((i for i, s in enumerate(_WORST_FIRST) if int(s) in present), len(_WORST_FIRST))


def state_payload(states) -> list[dict]:
    """bucket_state for series with any non-OK bucket (an all-ok panel draws no rug),
    ordered by the worst state present, then id."""
    df = pl.from_arrow(states)
    if df.is_empty():
        return []
    bad = df.filter(pl.col("state") != int(State.OK))["series_id"].unique()
    out = []
    for (sid,), g in (
        df.filter(pl.col("series_id").is_in(bad.implode()))
        .sort("ts_ms")
        .group_by("series_id", maintain_order=True)
    ):
        out.append({
            "id": sid, "ts": g["ts_ms"].to_list(), "state": g["state"].to_list(),
            "observed": g["observed"].to_list(), "expected": g["expected"].to_list(),
            "flags": g["flags"].to_list(),
        })  # fmt: skip
    return sorted(out, key=lambda s: (_worst_rank(s["state"]), s["id"]))


def rug_payload(states) -> tuple[list[dict], int]:
    """The series the time rug draws (capped, worst first) and how many more were left out."""
    rows = state_payload(states)
    return rows[:RUG_SERIES_CAP], max(0, len(rows) - RUG_SERIES_CAP)


def column_states(meta, dist):
    """Distribution columns as presence buckets: a returned column is observed even when n = 0."""
    cols = pl.from_arrow(dist.columns).select(
        "ts_ms", "series_id", pl.col("n").cast(pl.Float64).alias("avg"),
        pl.col("n").cast(pl.Float64).alias("min"), pl.col("n").cast(pl.Float64).alias("max"),
        pl.lit(1, pl.Int64).alias("count"),
    )  # fmt: skip
    return compute(
        cols.to_arrow(), dist.series["series_id"].to_pylist(), start_ms=meta.start_ms,
        end_ms=meta.end_ms, step_ms=meta.step_ms, resolution_ms=meta.step_ms, mode="presence",
        failed=[tuple(f) for f in meta.failed_spans],
    )  # fmt: skip


def series_labels(series_table) -> dict[str, dict]:
    """series_id -> labels; labels are self-produced, so a bad row never blocks a panel."""
    out: dict[str, dict] = {}
    for r in series_table.to_pylist():
        try:
            out[r["series_id"]] = json.loads(r["labels"])
        except (TypeError, json.JSONDecodeError):
            out[r["series_id"]] = {}
    return out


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


def empty_window(w: dict) -> dict:
    return {"start_ms": w["start_ms"], "end_ms": w["end_ms"], "n": 0.0, "columns": 0,
            "lo": [], "hi": [], "c": []}  # fmt: skip


def histogram_panel_data(panel, meta, dist, labels, caveats, width_px) -> dict:
    layer = panel.spec["layers"][0]
    raw = pl.from_arrow(dist.rows)
    rows, value_merge = merge_values(raw, dist.scheme, max(4, width_px // HIST_PX_PER_BAR))
    cols = pl.from_arrow(dist.columns)
    states = pl.from_arrow(column_states(meta, dist))

    def hists(frame):
        return [
            window_histogram(frame, cols, meta.step_ms, w["start_ms"], w["end_ms"])
            for w in layer["windows"]
        ]

    merged = hists(rows)
    # cumulative views (ecdf, quantile, ccdf) must read source buckets, never merged bars
    exact = hists(raw) if value_merge > 1 else None

    def window(k, w, sid):
        out = {"label": w["label"], **(merged[k].get(sid) or empty_window(w))}
        if exact is not None:
            src = exact[k].get(sid) or empty_window(w)
            out["source"] = {"lo": src["lo"], "hi": src["hi"], "c": src["c"]}
        # window_histogram's membership: ts > start and ts - step < end, on the step grid;
        # not clipped to the dataset, so columns the window asks for beyond it count as missing
        first = w["start_ms"] + 1
        last = w["end_ms"] + meta.step_ms - 1
        want = grid(first, last, meta.step_ms)
        g = states.filter((pl.col("series_id") == sid) & pl.col("ts_ms").is_in(want))
        out["expected_columns"] = len(want)
        out["unknown_columns"] = int((g["state"] == int(State.UNKNOWN)).sum())
        out["unknown"] = out["unknown_columns"] > 0
        # missing: wanted columns neither returned nor unknown. An unknown column may hold data
        # (a partial response is kept), so this is not expected - columns - unknown_columns
        absent = g.filter((pl.col("state") != int(State.UNKNOWN)) & (pl.col("observed") == 0))
        out["missing_columns"] = len(want) - g.height + absent.height
        return out

    series = [
        {
            "id": sid,
            "labels": lb,
            "windows": [window(k, w, sid) for k, w in enumerate(layer["windows"])],
        }
        for sid, lb in labels.items()
    ]
    n_min = meta.n_min or 0
    if any(0 < w["n"] < n_min for s in series for w in s["windows"]) and "low_count" not in caveats:
        caveats.append("low_count")
    # fractions and counts of a window cover only its observed columns (spec §7.3)
    wins = [w for s in series for w in s["windows"]]
    for code, hit in (
        # an unknown column is not a missing one (it is reported as untrusted)
        ("missing_data", any(w["missing_columns"] > 0 for w in wins)),
        ("untrusted_data", any(w["unknown"] for w in wins)),
    ):
        if hit and code not in caveats:
            caveats.append(code)
    return {"kind": "histogram", "mark": layer["mark"], "panel": panel.to_dict(),
            "dataset": meta.to_dict(), "effective_step_ms": meta.step_ms,
            "value_merge": value_merge, "series": series, "caveats": caveats}  # fmt: skip


def heatmap_panel_data(panel, meta, dist, labels, caveats, width_px) -> dict:
    rows = pl.from_arrow(dist.rows)
    cols = pl.from_arrow(dist.columns).with_columns(pl.lit(1, pl.Int64).alias("cover"))
    n_cols = (meta.end_ms - meta.start_ms) // meta.step_ms + 1
    factor = max(1, math.ceil(n_cols / max(1, width_px // PX_PER_COLUMN)))
    step = meta.step_ms * factor
    if factor > 1:
        rows, cols = rebucket_time(rows, cols, step)
    # source buckets holding each q: time-summed counts (additive), never value-merged
    bands = column_quantiles(rows, cols, QUANTILE_CHOICES)
    states = column_states(meta, dist)
    if factor > 1:
        states = coarsen(states, step)
    by_sid = {s["id"]: s for s in state_payload(states)}
    facet_h = FACET_HEIGHT_SINGLE if len(labels) <= 1 else FACET_HEIGHT_MULTI
    rows, value_merge = merge_values(rows, dist.scheme, max(4, facet_h // PX_PER_ROW))
    series = []
    for sid, lb in labels.items():
        c = cols.filter(pl.col("series_id") == sid)
        r = rows.filter(pl.col("series_id") == sid)
        series.append({
            "id": sid, "labels": lb,
            "ts": c["ts_ms"].to_list(), "n": c["n"].to_list(), "cover": c["cover"].to_list(),
            "cells": {"ts": r["ts_ms"].to_list(), "lo": r["bucket_lo"].to_list(),
                      "hi": r["bucket_hi"].to_list(), "c": r["count"].to_list()},
            "quantiles": bands.get(sid, {}),
            "state": by_sid.get(sid),
        })  # fmt: skip
    return {
        "kind": "heatmap", "mark": panel.spec["layers"][0]["mark"],
        "panel": panel.to_dict(), "dataset": meta.to_dict(),
        "effective_step_ms": step, "value_merge": value_merge, "facet_height_px": facet_h,
        "series": series, "caveats": caveats,
    }  # fmt: skip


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
            w = pooled_window(pl.from_arrow(dist.rows), pl.from_arrow(dist.columns), dm.step_ms,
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


def _kept(spec: ChartSpec) -> list[str] | None:
    """The kept series ids of a panel cut over the line budget (14y); None when it is not."""
    top = spec.layers[0].top if spec.layers else None
    return list(top["keep"]) if top else None


def reference_series(datasets, ref, meta, width_px: int, keep=None) -> list[dict]:
    """A reference dataset moved onto the panel's time grid, at the panel's resolution. With
    `keep` (a panel cut over the line budget), the other series are folded into one "others" row
    as the panel's own series are (qas7): after the LOD, like `split`."""
    _, rres = datasets.get(ref.series)
    table = shifted(rres.buckets, ref.shift_ms)
    if meta.representation != "quantile":  # same range and step as the panel => identical LOD grid
        table, _ = lod(
            table, meta.step_ms, TimeRange(meta.start_ms, meta.end_ms), width_px, meta.merge_kind
        )
    if keep is not None:
        table = fold(table, keep)
    return [
        {
            "id": sid,
            "ts": g["ts_ms"].to_list(),
            "avg": g["avg"].to_list(),
            "count": g["count"].to_list(),
        }
        for (sid,), g in pl.DataFrame(table).group_by("series_id", maintain_order=True)
    ]


def index_payload(datasets, spec: ChartSpec, meta, result, width_px: int) -> dict | None:
    v = spec.y.selected
    if v is None or v.mode != "indexed":
        return None
    keep = _kept(spec)
    if v.baseline == "window":
        a, b = iso(meta.start_ms - meta.step_ms)[11:16], iso(meta.end_ms)[11:16]
        cut = f"; {OTHERS_BASELINE['window']}" if keep is not None else ""
        buckets = fold(result.buckets, keep) if keep is not None else result.buckets
        return {
            "baseline": "window",
            "label": f"1 = each series' mean over {a}–{b}Z{cut}",
            "values": window_baselines(buckets),
        }
    ref = spec.references.get(v.baseline)
    if ref is None:
        return {
            "baseline": v.baseline,
            "label": "",
            "refused": f"no {v.baseline} reference fetched",
        }
    series = reference_series(datasets, ref, meta, width_px, keep)
    when = "last week" if ref.mode == "week" else "in the previous time range"
    cut = f"; {OTHERS_BASELINE['reference']}" if keep is not None else ""
    return {
        "baseline": v.baseline,
        "label": f"1 = the same series {when} (point by point{cut})",
        "series": series,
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


def limit_payload(datasets, ctx, meta, labels, width_px: int) -> dict:
    """The panel's context lines (limits, thresholds, reference series), each with its provenance
    and, for a metric target, its series; or why there are none."""
    if ctx is None or not ctx.lines:
        why = next(
            (
                n.split(": ", 1)[-1]
                for n in (ctx.notes if ctx else [])
                if n.startswith(("limit_unavailable", "context_unavailable"))
            ),
            None,
        )
        return {
            "available": False,
            "reason": why
            or "the catalog has no bounded_by, threshold_by or same_quantity relation for this metric",
        }
    lines = []
    for ln in ctx.lines:
        out = {
            "kind": ln.kind,
            "metric": ln.metric,
            "label": ln.label or (f"limit {ln.metric}" if ln.kind == "limit" else ln.metric),
            "hi": ln.hi,
            "tone": ln.tone,
            "value": ln.value,
            "origin": ln.origin,
            "confidence": ln.confidence,
            "basis": ln.basis,
        }
        if ln.dataset is not None:
            lmeta, res = datasets.get(ln.dataset)
            table, _ = lod(
                res.buckets,
                meta.step_ms,
                TimeRange(meta.start_ms, meta.end_ms),
                width_px,
                lmeta.merge_kind,
            )
            out["series"] = series_payload(table, series_labels(res.series))
        lines.append(out)
    return {"available": True, "lines": lines}


def without_data(layer: dict) -> dict:
    """An overlay layer as availability only: its series are dropped (a layer that is switched off
    is not sent), its description and provenance stay."""
    out = {k: v for k, v in layer.items() if k not in ("series", "unmatched")}
    if "lines" in out:
        out["lines"] = [{k: v for k, v in ln.items() if k != "series"} for ln in out["lines"]]
    return out


def ghost_payload(datasets, spec: ChartSpec, meta, width_px: int) -> dict:
    ref = spec.references.get("week")
    if ref is None:
        return {"available": True, "loaded": False, "label": "last week"}
    return {
        "available": True,
        "loaded": True,
        "label": ref.label or "last week",
        "series": reference_series(datasets, ref, meta, width_px, _kept(spec)),
    }
