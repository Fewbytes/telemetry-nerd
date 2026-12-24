"""Seasonal comparison for latency (bead lkn.7): the histogram per cycle.

compare_seasonal on a percentile series (with the histogram behind it) or on a distribution
dataset fetches the histogram for now and for each previous cycle at the same local phase, and
compares the cycles' window histograms: share above a threshold (exact at a bucket edge) against
the spread of the previous cycles' shares, and a shape distance per cycle. Percentiles are never
pooled or averaged across cycles. Statistics: analysis/seasonal_dist.py.
"""

from __future__ import annotations

import json
import math
from collections.abc import Awaitable, Callable
from datetime import UTC, date, datetime
from zoneinfo import ZoneInfo

import numpy as np
import polars as pl

from telemetry_nerd.analysis import sources
from telemetry_nerd.analysis.distlod import window_histogram
from telemetry_nerd.analysis.seasonal import EXCLUDED_SOURCE, crosses_dst
from telemetry_nerd.analysis.seasonal_dist import (
    Hist,
    TailComparison,
    choose_tail,
    common_edges,
    compare_tail,
    default_threshold,
    snap,
)
from telemetry_nerd.core.seasonal_ops import VERDICT_SOURCE, requested_schemes, scheme_shifts
from telemetry_nerd.core.signal_ops import SERIES_BUDGET
from telemetry_nerd.core.wire import add_caveats, sig, statistic
from telemetry_nerd.datasets.store import DatasetStore
from telemetry_nerd.model.time import format_duration, iso

MAX_POINTS = 2000

NO_HISTOGRAM = (
    "compare_seasonal refused on a percentile series whose histogram is not known (summary "
    "quantiles, or a form not recognised): a reference across cycles would aggregate "
    "percentiles over time (hint: compare the histogram per cycle: query_distribution the "
    "_bucket histogram and compare_seasonal that dataset, or write the percentile as "
    "histogram_quantile(q, sum by (le) (rate(x_bucket[5m]))); or compare the request rate)"
)


def _key(labels: dict) -> str:
    return json.dumps(labels, sort_keys=True)


def _window(start: str, end: str, label: str) -> str:
    return f'{{"start": "{start}", "end": "{end}", "label": "{label}"}}'


def draw_text(dataset_id: str, last: dict | None) -> str:
    """How to draw a latency comparison (bead 9lv): the seasonal panel plots a series against
    its previous cycles point by point; the latency comparison is one window histogram (and one
    share above the threshold) per cycle, so there is no curve to draw there. Concrete calls when
    a comparison ran: now's dataset and window, then the first previous cycle's."""
    why = (
        f"no seasonal panel for {dataset_id}: its compare_seasonal compares one window histogram "
        "per cycle (the share above the threshold), not a curve over time, so "
        'show(mark="seasonal") draws plain series only'
    )
    if last is None:
        return (
            f'{why} (hint: compare_seasonal("{dataset_id}") first; each cycle of its reference '
            'lists a distribution dataset and window to draw with mark="histogram")'
        )
    now = last["now"]
    calls = [
        (
            f'now: show("{now["dataset"]}", question, mark="histogram", '
            f"windows=[{_window(now['start'], now['end'], 'now')}])"
        )
    ]
    if c := last.get("cycle"):
        calls.append(
            f'previous cycle {c["j"]}: show("{c["dataset"]}", question, mark="histogram", '
            f"windows=[{_window(c['start'], c['end'], '-' + str(c['j']))}])"
        )
    return (
        f"{why}. Draw the histograms per cycle: {'; '.join(calls)}; any other cycle likewise "
        "from series[].reference.cycles[] (dataset, start, end); cite share_over.evidence for "
        "the number"
    )


class SeasonalDistOps:
    def __init__(
        self,
        datasets: DatasetStore,
        query_distribution: Callable[..., Awaitable[dict]],
    ) -> None:
        self._datasets = datasets
        self._qd = query_distribution
        self._last: dict[str, dict] = {}  # dataset -> what to draw from its latest comparison

    def draw(self, dataset_id: str) -> str:
        """The refusal for show(mark='seasonal') on a percentile or distribution dataset."""
        return draw_text(dataset_id, self._last.get(dataset_id))

    @staticmethod
    def applies(meta) -> bool:
        return meta.representation in ("quantile", "distribution")

    def _hists(self, dataset_id: str, w0: int, w1: int, j: int) -> dict[str, Hist]:
        """Per series (by labels): the window histogram over (w0, w1]."""
        meta, dist = self._datasets.get_distribution(dataset_id)
        rows = dist.rows
        cols = dist.columns
        assert isinstance(rows, pl.DataFrame) and isinstance(cols, pl.DataFrame)
        labels = {r["series_id"]: json.loads(r["labels"]) for r in dist.series.to_dicts()}
        expected = max(1, -(-(w1 - w0) // meta.step_ms))
        out = {}
        for sid, h in window_histogram(rows, cols, meta.step_ms, w0, w1).items():
            out[_key(labels.get(sid, {}))] = Hist(
                j, h["start_ms"], h["end_ms"], np.asarray(h["lo"], float),
                np.asarray(h["hi"], float), np.asarray(h["c"], float),
                min(1.0, h["columns"] / expected), dataset_id,
            )  # fmt: skip
        return out

    async def compare(
        self,
        dataset_id: str,
        cycles: list[str] | None,
        tz: str,
        exclude: list[str] | None,
        threshold: float | None,
        actor: str,
    ) -> dict:
        plan = await self.plan(dataset_id, cycles, tz, exclude, actor)
        out, last = self.judge(dataset_id, plan, threshold)
        self._last[dataset_id] = last
        return out

    def remember(self, dataset_id: str, last: dict) -> None:
        self._last[dataset_id] = last

    async def plan(
        self,
        dataset_id: str,
        cycles: list[str] | None,
        tz: str,
        exclude: list[str] | None,
        actor: str,
    ) -> dict:
        """The daemon half (spec 1.3): checks and fetches the now and cycle distributions. The
        plan is JSON: the compute call `seasonal_dist.compare` judges it (`judge`)."""
        meta = self._datasets.meta(dataset_id)
        if not meta.histogram:
            raise ValueError(NO_HISTOGRAM)
        n = (meta.end_ms - meta.start_ms) // meta.step_ms + 1
        if n > MAX_POINTS:
            raise ValueError(
                f"{n} steps (max {MAX_POINTS}) (hint: re-query the window at a coarser step)"
            )
        wanted = requested_schemes(cycles)
        try:
            days = sorted({date.fromisoformat(d.strip()) for d in exclude or []})
        except ValueError as e:
            raise ValueError(f"exclude takes local dates like 2026-12-25, got {exclude!r}") from e
        sel, by = meta.histogram["selector"], list(meta.histogram.get("by") or [])
        step = meta.step_ms if meta.representation == "distribution" else max(
            meta.step_ms, 2 * meta.resolution_ms
        )  # fmt: skip
        w0, w1 = meta.start_ms - meta.step_ms, meta.end_ms  # buckets: (ts - step, ts]

        async def fetch(a: int, b: int) -> str:
            out = await self._qd(
                sel, by, start=str(a + step), end=str(b), step=format_duration(step),
                source=meta.source, actor=actor,
            )  # fmt: skip
            return out["dataset"]

        now_ds = dataset_id if meta.representation == "distribution" else await fetch(w0, w1)
        refs: dict[str, list[dict]] = {}
        dst = False
        excl: dict[str, list[int]] = {}
        zone = ZoneInfo(tz) if tz != "UTC" else UTC
        all_shifts, unavailable = scheme_shifts(meta, n, wanted, tz)
        for scheme, sh in all_shifts.items():
            dst |= tz != "UTC" and crosses_dst(sh)
            refs[scheme], excl[scheme] = [], []
            for j, row in enumerate(sh, 1):
                ok = row[~np.isnan(row)]
                if ok.size == 0:
                    continue
                a, b = w0 - int(ok[0]), w1 - int(ok[-1])  # wall-clock window of cycle j
                refs[scheme].append(
                    {"j": j, "start_ms": a, "end_ms": b, "dataset": await fetch(a, b)}
                )
                d0 = datetime.fromtimestamp(a / 1000, UTC).astimezone(zone).date()
                d1 = datetime.fromtimestamp((b - 1) / 1000, UTC).astimezone(zone).date()
                if any(d0 <= d <= d1 for d in days):
                    excl[scheme].append(j)
        return {
            "now": now_ds, "w0": w0, "w1": w1, "step": step, "selector": sel, "by": by, "tz": tz,
            "refs": refs, "excluded": excl, "dst": bool(dst), "unavailable": unavailable,
        }  # fmt: skip

    def datasets_of(self, plan: dict) -> list[str]:
        return [plan["now"], *(r["dataset"] for rs in plan["refs"].values() for r in rs)]

    def judge(self, dataset_id: str, plan: dict, threshold: float | None) -> tuple[dict, dict]:
        """The compute half: the window histograms and the tail comparison of a fetched plan.
        Returns the answer and what `show` draws from it (`_last`)."""
        now_ds, w0, w1, tz = plan["now"], plan["w0"], plan["w1"], plan["tz"]
        sel, by, step = plan["selector"], plan["by"], plan["step"]
        now = self._hists(now_ds, w0, w1, 0)
        refs: dict[str, list[dict[str, Hist]]] = {
            scheme: [self._hists(r["dataset"], r["start_ms"], r["end_ms"], r["j"]) for r in rs]
            for scheme, rs in plan["refs"].items()
        }
        excl = {scheme: set(js) for scheme, js in plan["excluded"].items()}
        unavailable = plan["unavailable"]

        series, caveats = [], (["dst_wall_clock"] if plan["dst"] else [])
        for key, h_now in list(now.items())[:SERIES_BUDGET]:
            schemes = {
                s: [
                    cyc.get(key) or Hist(j, 0, 0, np.array([]), np.array([]), np.array([]), 0.0)
                    for j, cyc in enumerate(cs, 1)
                ]
                for s, cs in refs.items()
            }
            every = [h_now, *[h for hs in schemes.values() for h in hs]]
            edges = common_edges(every)
            if threshold is None:
                x, enough = default_threshold([h for hs in schemes.values() for h in hs], edges)
                how = (
                    "default: the bucket edge where the previous cycles' pooled share above is "
                    "nearest 1% (chosen from the reference, not from now)"
                )
            else:
                x, enough = snap(threshold, edges), True
                how = "requested" if x == threshold else f"requested {threshold:g}, snapped to the nearest bucket edge shared by every cycle (exact there; never interpolated)"  # fmt: skip
            pick, scores = choose_tail(h_now, schemes, x, excl)
            scheme = pick or list(schemes)[-1]
            c = compare_tail(h_now, schemes[scheme], x, scheme, excl.get(scheme, set()))
            if not enough and x is not None and "few_over_threshold" not in c.caveats:
                c.caveats.append("few_over_threshold")
            add_caveats(caveats, c.caveats)
            series.append(self._series(dataset_id, json.loads(key), c, scores, x, how, tz))
        first = next(
            (c for s in series for c in s["reference"]["cycles"] if c.get("dataset")), None
        )
        last = {
            "now": {"dataset": now_ds, "start": iso(w0), "end": iso(w1)},
            "cycle": first and {k: first[k] for k in ("j", "dataset", "start", "end")},
        }
        return {
            "dataset": dataset_id,
            "kind": "distribution",
            "histogram": {"selector": sel, "by": by, "now": now_ds},
            "window": {"start": iso(w0), "end": iso(w1), "step": format_duration(step)},
            "alignment": (
                "UTC: cycles are whole days/weeks in UTC"
                if tz == "UTC"
                else f"local time {tz}: each cycle's window is the same local wall-clock window"
            ),
            "schemes": {
                **{s: f"{len(r)} cycles fetched" for s, r in refs.items()},
                **{s: f"unavailable: {why}" for s, why in unavailable.items()},
            },
            "method": (
                "per cycle: the window histogram (bucket counts summed over the window). Share "
                "above the threshold per cycle, exact at a bucket edge; band = Student t "
                "prediction interval of the cycles' logit shares (k-1 df, never tighter than "
                "binomial noise). Percentiles are never pooled or averaged across cycles."
            ),
            "series": series,
            "caveats": caveats,
            "draw": draw_text(dataset_id, last),
        }, last

    @staticmethod
    def _series(dataset_id, labels, c: TailComparison, scores, x, how, tz) -> dict:
        def cyc(h: Hist) -> dict:
            d: dict = {"j": h.j, "start": iso(h.start_ms), "end": iso(h.end_ms), "n": sig(h.n)}
            if x is not None and h.n > 0:
                d["share_over"] = sig(h.over(x) / h.n, 3)
            d["dataset"] = h.dataset
            return d

        k = len(c.kept)
        where = "UTC" if tz == "UTC" else f"local time {tz}"
        label = (
            f"the {k} preceding windows (no daily/weekly cycle helps)"
            if c.scheme == "previous"
            else f"the same window on the previous {k} {'days' if c.scheme == '1d' else 'weeks'}, "
            f"aligned by {where}"
        )
        out: dict = {
            "labels": labels,
            "verdict": c.verdict,
            "direction": c.direction,
            "reasons": c.reasons,
            "threshold": {"x": x, "how": how},
            "now": {"n": sig(c.now.n), **({"share_over": sig(c.now.over(x) / c.now.n, 3)}
                                          if x is not None and c.now.n > 0 else {})},
            "reference": {
                "scheme": c.scheme,
                "label": label,
                "cycles": [cyc(h) for h in c.kept],
                "excluded": [{**cyc(h), "reason": why, "source": EXCLUDED_SOURCE[why]}
                             for h, why in c.excluded],
                "scores": {s: sig(v, 3) for s, v in scores.items()},
            },
        }  # fmt: skip
        if src := VERDICT_SOURCE.get(c.verdict):
            out["source"] = src
        # spec §5.4: labelled findings (the cycles' spread of the share is the envelope)
        var = [
            sources.item(EXCLUDED_SOURCE[why], f"previous {c.scheme} cycle {h.j} excluded: {why}",
                         cycle=h.j)
            for h, why in c.excluded
        ]  # fmt: skip
        out["variation"] = var
        if c.share is None:
            var += sources.measurement_items(c.caveats)
            return out
        sh = c.share
        var.insert(0, sources.item(
            sources.COMMON, f"normal band of the share above {x:g}: the spread across {k} "
            "previous cycles (the common-cause envelope)",
        ))  # fmt: skip
        if c.verdict in VERDICT_SOURCE:
            var += [sources.item(VERDICT_SOURCE[c.verdict], r) for r in c.reasons]
        out["share_over"] = {
            "value": sig(sh.value, 3), "normal_90": [sig(sh.normal[0], 3), sig(sh.normal[1], 3)],
            "interval_99": [sig(sh.p_interval[0], 3), sig(sh.p_interval[1], 3)],
            "centre": sig(sh.centre, 3), "flagged": sh.flagged,
            "evidence": statistic(
                dataset_id, "seasonal_share_over", sig(sh.value, 3),
                [sig(sh.normal[0], 3), sig(sh.normal[1], 3)],
                f"share above {x:g} per cycle from histogram counts; 90% range of a normal cycle "
                f"from the spread of {k} cycles (t, {k - 1} df, logit)",
                {"x": x, "reference": c.scheme, "cycles": k, "tz": tz, "n": sig(c.now.n)},
                source=sources.SPECIAL if sh.flagged else sources.COMMON,
            ),
        }  # fmt: skip
        if math.isfinite(c.shape):
            prev = [v for v in c.shape_previous if math.isfinite(v)]
            out["shape"] = {
                "distance": sig(c.shape, 3),
                "previous_cycles": [sig(v, 3) for v in prev],
                "beyond_previous": bool(prev) and c.shape > max(prev),
                # descriptive, not a test: a shape beyond every cycle is not attributed
                **({"source": sources.UNDETERMINED} if prev and c.shape > max(prev) else {}),
                "method": "largest |CDF difference| at the shared bucket edges: now vs the kept "
                          "cycles' summed counts, each cycle vs the others (descriptive: with k "
                          "cycles, now exceeds all of them by chance 1/(k+1) of the time)",
            }  # fmt: skip
            if prev and c.shape > max(prev):
                var.append(sources.item(
                    sources.UNDETERMINED, "distribution shape further from the reference than "
                    "every previous cycle (descriptive: happens by chance 1/(k+1) of the time)",
                ))  # fmt: skip
        var += sources.measurement_items(c.caveats)
        return out
