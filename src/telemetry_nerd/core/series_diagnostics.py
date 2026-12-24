"""analyze: one-call series diagnostics for Claude and the SPC panel (bead lkn.1).

Preconditions, coarsening and gap rules come from SignalOps._prepare (as for spectrum). The
baseline window is stated, defaults to the first half of the range, and is the ONLY data the
control limits see. Every headline number carries an interval and an `evidence` statistic.
"""

from __future__ import annotations

import json
from collections.abc import Awaitable, Callable

import numpy as np

from telemetry_nerd.analysis import born_counters, sources
from telemetry_nerd.analysis.count_chart import ABOVE_CLUSTERED, ABOVE_POISSON, count_chart
from telemetry_nerd.analysis.count_chart import METHOD as COUNT_METHOD
from telemetry_nerd.analysis.diagnostics import (
    DEPARTURE_METHOD,
    DISPERSION_CONFIDENCE,
    HISTORY_THIN_STEPS,
    MIN_DIAGNOSE_POINTS,
    NEW_EVENTS_METHOD,
    Condition,
    Departure,
    Diagnosis,
    NewEvents,
    detector_source,
    diagnose,
    shift_source,
    violation_sources,
)
from telemetry_nerd.analysis.exact_level import HELD_LEVEL_METHOD
from telemetry_nerd.analysis.excursion import METHOD as EXCURSION_METHOD
from telemetry_nerd.analysis.excursion import Excursion
from telemetry_nerd.analysis.exprkind import events_per_step, range_windows_ms, rate_interval_ms
from telemetry_nerd.analysis.profile import seasonal_shape
from telemetry_nerd.analysis.seasonal import DEFAULT_K, cycle_shifts
from telemetry_nerd.analysis.sources import COMMON, SPECIAL, UNDETERMINED
from telemetry_nerd.analysis.spc import CUSUM_H, CUSUM_K, EWMA_L, EWMA_LAMBDA
from telemetry_nerd.analysis.spectrum import MIN_POINTS, spectrum
from telemetry_nerd.analysis.stability import EXACT_STEP_METHOD, SHIFT_METHOD, SHIFT_METHOD_SHORT
from telemetry_nerd.core.profiles import ProfileCounts, SeasonalShapes
from telemetry_nerd.core.signal_ops import (
    SPECTRUM_CAP,
    Prepared,
    SignalOps,
    human_period,
    same_grid,
)
from telemetry_nerd.core.wire import (
    Memo,
    add_caveats,
    measurement_caveats,
    sig,
    sig_pair,
    statistic,
)
from telemetry_nerd.datasets.store import DatasetMeta
from telemetry_nerd.model.time import format_duration, iso
from telemetry_nerd.sources.base import SourceError

MAX_VIOLATIONS_LISTED = 5
GAP_HANDLING = (
    "gaps are never filled: run rules break at a gap; across g missing steps the EWMA decays "
    "by (1-lambda)^g and each CUSUM side drains by g*k, so a long gap restarts them "
    "(conservative: the in-control ARL can only grow)"
)
#: (source, expr, exclude_start_ms, exclude_end_ms) -> the operating profile's seasonal models
#: re-fitted without that span, or None
ShapeLookup = Callable[[str, str, int, int], SeasonalShapes | None]
#: the same -> the operating profile's event counts per profile step without that span, or None
#: (the departure test's clean spread, mfox)
CountsLookup = Callable[[str, str, int, int], ProfileCounts | None]
#: the series' own earlier history the departure test's longer baseline is fetched over (mfox,
#: n5i0), in steps of the dataset's step: HISTORY_SPANS times the range, at least
#: HISTORY_MIN_STEPS (a clean spread needs a few clusters; under a stationary episode null the
#: judged-dispersion fallback stays under 1% false alarms from ~480 baseline steps), at most
#: HISTORY_MAX_STEPS (one fetch under the analyze point cap)
HISTORY_MIN_STEPS = 720
HISTORY_SPANS = 24
HISTORY_MAX_STEPS = 4032
#: analyze(baseline=...) -> the cycle scheme of seasonal comparison (lkn.2) whose alignment it reuses
REFERENCE_SCHEMES = {"previous": "previous", "day": "1d", "week": "1w"}
Run = tuple[Prepared, tuple[int, int, str], dict[str, Diagnosis], dict[str, dict]]


def future_range(meta: DatasetMeta, now_ms: int | None) -> bool:
    """The requested range is PARTLY in the future: some of it is already observed (now_ms
    falls inside it), the rest cannot exist yet (telemetry-nerd-k9sn). `now_ms` before the
    range's start is a different, unrelated situation (e.g. a mock clock in a test unrelated to
    the dataset's own timestamps) and is not called "future" here."""
    return now_ms is not None and meta.start_ms <= now_ms < meta.end_ms


def default_baseline(meta: DatasetMeta, now_ms: int | None = None) -> tuple[int, int]:
    """First half of the dataset's OBSERVED range, on whole steps: [start, end). When the
    requested range's end is still in the future (telemetry-nerd-k9sn), the split is over the
    span that actually exists, not the full requested range: a range mostly in the future would
    otherwise put a thin sliver of real data as "the first half" and call the rest (future steps
    that cannot exist yet) the window being judged."""
    end = min(meta.end_ms, now_ms) if future_range(meta, now_ms) else meta.end_ms
    steps = (end - meta.start_ms) // meta.step_ms + 1
    return meta.start_ms, meta.start_ms + (steps // 2) * meta.step_ms


def resolve_baseline(
    meta: DatasetMeta, start_ms: int | None, end_ms: int | None, now_ms: int | None = None
) -> tuple[int, int, str]:
    if start_ms is None and end_ms is None:
        s, e = default_baseline(meta, now_ms)
        basis = "first half of the range (default)"
        if future_range(meta, now_ms):
            basis = "first half of the observed range (default; the requested range extends past now)"  # fmt: skip
        return s, e, basis
    s = meta.start_ms if start_ms is None else start_ms
    e = meta.end_ms + meta.step_ms if end_ms is None else end_ms
    if not meta.start_ms - meta.step_ms <= s < e <= meta.end_ms + meta.step_ms:
        raise ValueError(
            f"baseline {iso(s)}..{iso(e)} must lie inside the dataset range "
            f"{iso(meta.start_ms)}..{iso(meta.end_ms)} (hint: pick a calm stretch before the "
            "period you want to judge)"
        )
    return s, e, "stated"


def reference_baseline(meta: DatasetMeta, ref: dict) -> tuple[int, int, str]:
    """[start, end) spanning every reference window, and its stated label."""
    span = meta.end_ms - meta.start_ms + meta.step_ms
    shifts = [r["shift_ms"] for r in ref["refs"]]
    return meta.start_ms - max(shifts), meta.start_ms - min(shifts) + span, ref["label"]


def reference_windows(meta: DatasetMeta, ref: dict) -> list[dict]:
    span = meta.end_ms - meta.start_ms + meta.step_ms
    return [
        {"start": iso(meta.start_ms - r["shift_ms"]), "end": iso(meta.start_ms - r["shift_ms"] + span),
         "dataset": r["dataset"]}
        for r in sorted(ref["refs"], key=lambda r: -r["shift_ms"])
    ]  # fmt: skip


def reference_label(baseline: str, k: int, span_ms: int, tz: str) -> str:
    span = format_duration(span_ms)
    if baseline == "previous":
        if k == 1:
            return f"the preceding {span} time range (fetched separately)"
        return f"the {k} preceding {span} time ranges (fetched separately)"
    unit = "day" if baseline == "day" else "week"
    where = "UTC" if tz == "UTC" else f"local time {tz}"
    days = f"previous {unit}" if k == 1 else f"previous {k} {unit}s"
    return f"the same {span} time range on the {days}, aligned by {where} (fetched separately)"


def absent_as_zero(prep: Prepared, sid: str, sibling: str | None) -> dict | None:
    """What was read as 0 for one series (born_counters), stated with its assumption."""
    f = (prep.absent_zero or {}).get(sid)
    if f is None or prep.born is None:
        return None
    if prep.ratio is not None:  # the ratio's numerator, against its denominator (wr6j)
        return {
            "steps": f.lead + f.trail, "before_first_point": f.lead, "after_last_point": f.trail,
            "of": "numerator", "live_sibling": prep.ratio["denominator"],
            "assumption": born_counters.RATIO_ASSUMPTION, "onset_bias": born_counters.ONSET_BIAS,
        }  # fmt: skip
    return {
        "steps": f.lead + f.trail, "before_first_point": f.lead, "after_last_point": f.trail,
        "live_sibling": (
            {"dataset": sibling, "expr": prep.born.complement} if sibling
            else "the other series of this dataset with the same labels but another "
            + "/".join(prep.born.outcome)
        ),
        "assumption": born_counters.ASSUMPTION, "onset_bias": born_counters.ONSET_BIAS,
    }  # fmt: skip


def history_steps(meta: DatasetMeta) -> int:
    """Steps of earlier history the departure test's longer baseline asks for (HISTORY_*)."""
    steps = (meta.end_ms - meta.start_ms) // meta.step_ms + 1
    return int(min(HISTORY_MAX_STEPS, max(HISTORY_MIN_STEPS, HISTORY_SPANS * steps)))


def wants_history(out: dict) -> bool:
    """An analyze summary with a departure test (a sparse or zero event-count baseline) that
    ran without the series' earlier history: fetching it may decide the departure (mfox)."""
    return any(
        (dep := (s.get("stability") or {}).get("departure")) is not None and "history" not in dep
        for s in out.get("series", [])
    )


def longer_baseline(meta: DatasetMeta, dep: Departure, base_end_ms: int) -> dict:
    """n5i0: a departure left undetermined on the judged steps' own dispersion (no clean
    spread) may be decided over an earlier start: the structured way to ask for it."""
    first = dep.history_start_ms if dep.history_start_ms is not None else meta.start_ms
    if dep.history_check is not None:
        first = dep.history_check.history_start_ms
    start = first - history_steps(meta) * meta.step_ms
    why = (
        "the clustered model's dispersion came from the judged steps themselves (no earlier "
        "history or operating profile with enough events to estimate the spread): an episode "
        "as long as the judged window cannot be told from a change against this baseline. "
    )
    if (c := dep.failed) is not None and c.name == "history_one_rate":
        hc = dep.history_check
        why = (
            f"insufficient data: the series' earlier history ({hc.history_steps} steps) is not "
            f"one rate with the range's baseline ({hc.describe()}), so it is neither a longer "
            "baseline nor a spread. If the rate changed before the range, set baseline_start / "
            "baseline_end on a stretch at the range's own rate instead. "
        )
    elif c is not None and c.name == "spread_or_long_baseline":
        why = (
            f"insufficient data: no clean spread and too short a baseline (requires {c.required}; "
            f"observed {c.observed}): the judged steps' own D would under-state an episode as "
            "long as the judged window, and a short baseline cannot show its rarity. "
        )
    elif c is not None:
        why = (
            f"insufficient data: the departure rests on the history, but the range's own "
            f"baseline is too short to rule out a rate that rose at the range's start (requires "
            f"{c.required}; observed {c.observed}). "
        )
        if dep.history_zero_steps and not dep.history_events:
            why += (
                "The series is absent from its whole history while its live sibling reports (a "
                "counter born in the range: 0 events there), so an earlier start reads as 0 "
                f"events too and gives the range a baseline of >= {HISTORY_THIN_STEPS} steps. "
            )
    return {
        "start": iso(start), "end": iso(meta.end_ms), "step": format_duration(meta.step_ms),
        "baseline_start": iso(start), "baseline_end": iso(base_end_ms),
        "why": why + (
            "Query the expression over [start, end] at this step and analyze it with this "
            "baseline: earlier episodes like it give their spread, a long stretch without any "
            "their rarity"
        ),
    }  # fmt: skip


def window_hint(meta: DatasetMeta) -> str | None:
    """When the expression's own range window spans many steps (rate(x[1m]) read every 5 s),
    each point averages over it and neighbours share most of their data: the series holds about
    span / window independent values whatever the step (wbw). Says so, with the shorter window
    this source's resolution allows."""
    ws = range_windows_ms(meta.expr)
    if not ws:
        return None
    w = max(ws)
    k = w // max(meta.step_ms, 1)
    short = rate_interval_ms(meta.step_ms, meta.resolution_ms)
    if k < 4 or short >= w:
        return None
    return (
        f"the expression's own [{format_duration(w)}] query window spans {k} query steps: each point averages "
        f"over it, so neighbouring points share most of their data and the range holds only "
        f"~{max(1, (meta.end_ms - meta.start_ms) // w)} independent values; a shorter query window "
        f"keeps more: [$__rate_interval] is {format_duration(short)} at this step and the "
        f"source's {format_duration(meta.resolution_ms)} series interval"
    )


class SeriesDiagnostics:
    def __init__(
        self,
        signal: SignalOps,
        shapes: ShapeLookup | None = None,
        query: Callable[..., Awaitable[dict]] | None = None,
        counts: CountsLookup | None = None,
    ) -> None:
        self._signal = signal
        self._shapes = shapes
        self._query = query
        self._counts = counts
        self._history: dict[str, str] = {}  # dataset -> its fetched earlier history (mfox)
        self._memo: Memo[Run] = Memo()
        self._last: dict[str, dict | None] = {}  # dataset -> reference config of the last analyze
        self._siblings: dict[str, str] = {}  # dataset -> its live-sibling dataset (born_counters)
        self._ratios: dict[str, tuple[str, str]] = {}  # dataset -> (numerator, denominator) (wr6j)

    # live siblings of counters born on their first event (born_counters) ------------------------
    def sibling_of(self, dataset_id: str) -> str | None:
        """The fetched live-sibling dataset of `dataset_id`, if any: remembered, or found in the
        dataset store (same source, complement expression, covering the range on the same grid),
        so a panel drawn later (or after a restart) reads the series exactly as analyze did."""
        if (hit := self._siblings.get(dataset_id)) is not None:
            return hit
        born = self._signal.born(dataset_id)
        if born is None or born.complement is None:
            return None
        meta = self._signal.datasets.meta(dataset_id)
        for m in self._signal.datasets.list_metas():
            if m.expr == born.complement and same_grid(m, meta) and not m.code_node:
                self._siblings[dataset_id] = m.id
                return m.id
        return None

    async def fetch_sibling(self, dataset_id: str, actor: str) -> str | None:
        """Fetch the live sibling of a counter born on its first event (the outcome matcher
        negated, same range and step) so absence can be read as 0 where the instrument is
        provably alive. None when the expression has no such reading or no source can say."""
        if (hit := self.sibling_of(dataset_id)) is not None:
            return hit
        born = self._signal.born(dataset_id)
        if born is None or born.complement is None or self._query is None:
            return None
        meta = self._signal.datasets.meta(dataset_id)
        try:
            out = await self._query(
                born.complement, start=str(meta.start_ms), end=str(meta.end_ms),
                step=format_duration(meta.step_ms), source=meta.source, actor=actor,
            )  # fmt: skip
        except (SourceError, ValueError):
            return None  # unchecked: absence stays missing data
        sib = out["dataset"]
        if not same_grid(self._signal.datasets.meta(sib), meta):
            return None
        self._siblings[dataset_id] = sib
        return sib

    # the series' own earlier history (the departure test's longer baseline, mfox/n5i0) -------
    def history_of(self, dataset_id: str) -> str | None:
        """A dataset of the same source, expression and step grid ending the step before
        `dataset_id` starts (remembered, or found in the store: the longest), if any."""
        if (hit := self._history.get(dataset_id)) is not None:
            return hit
        meta = self._signal.datasets.meta(dataset_id)
        if meta.code_node or meta.derived:
            return None
        best = None
        for m in self._signal.datasets.list_metas():
            if (
                m.id != dataset_id and m.source == meta.source and m.expr == meta.expr
                and m.step_ms == meta.step_ms and not m.code_node and not m.derived
                and m.end_ms == meta.start_ms - meta.step_ms
                and (best is None or m.start_ms < best.start_ms)
            ):  # fmt: skip
                best = m
        if best is not None:
            self._history[dataset_id] = best.id
        return best.id if best else None

    async def fetch_history(self, dataset_id: str, actor: str) -> str | None:
        """Fetch the series' own earlier history (same expression and step, `history_steps`
        before the range, through the cache) for the departure test of an event count: a
        longer baseline and a spread clean of the judged steps. None when the expression
        counts no events or nothing can be fetched (the departure then says so)."""
        if (hit := self.history_of(dataset_id)) is not None:
            return hit
        meta = self._signal.datasets.meta(dataset_id)
        if (
            self._query is None or meta.code_node or meta.derived
            or self._signal.events_scale(dataset_id, meta.step_ms) is None
        ):  # fmt: skip
            return None
        end = meta.start_ms - meta.step_ms
        try:
            out = await self._query(
                meta.expr, start=str(end - (history_steps(meta) - 1) * meta.step_ms),
                end=str(end), step=format_duration(meta.step_ms), source=meta.source,
                actor=actor, purpose={"role": "baseline_history", "for": dataset_id},
            )  # fmt: skip
        except (SourceError, ValueError):
            return None
        hist = out["dataset"]
        if self._signal.datasets.meta(hist).step_ms != meta.step_ms:
            return None
        self._history[dataset_id] = hist
        if meta.query_language == "promql":
            await self.fetch_sibling(hist, actor)  # a born counter's zeros before the range
        return hist

    # ratios over a born counter (wr6j) ---------------------------------------------------------
    def ratio_of(self, dataset_id: str) -> tuple[str, str] | None:
        """The fetched (numerator, denominator) datasets of a ratio over a born counter:
        remembered, or found in the store (same source, the parts' expressions, same grid)."""
        if (hit := self._ratios.get(dataset_id)) is not None:
            return hit
        br = self._signal.born_ratio(dataset_id)
        if br is None:
            return None
        meta = self._signal.datasets.meta(dataset_id)
        found = []
        for expr in (br.numerator, br.denominator):
            m = next(
                (m for m in self._signal.datasets.list_metas()
                 if m.expr == expr and same_grid(m, meta) and not m.code_node),
                None,
            )  # fmt: skip
            if m is None:
                return None
            found.append(m.id)
        self._ratios[dataset_id] = (found[0], found[1])
        return self._ratios[dataset_id]

    async def fetch_ratio(self, dataset_id: str, actor: str) -> tuple[str, str] | None:
        """Fetch the numerator and denominator of a ratio over a born counter (same range and
        step) so analyze computes the ratio with the numerator read as 0 where the denominator
        reports: PromQL's division drops those steps (wr6j). None when the expression has no
        such reading or the parts cannot be fetched (the skipped series then carry the rewrite
        hint)."""
        if (hit := self.ratio_of(dataset_id)) is not None:
            return hit
        br = self._signal.born_ratio(dataset_id)
        if br is None or self._query is None:
            return None
        meta = self._signal.datasets.meta(dataset_id)
        got = []
        for expr in (br.numerator, br.denominator):
            try:
                out = await self._query(
                    expr, start=str(meta.start_ms), end=str(meta.end_ms),
                    step=format_duration(meta.step_ms), source=meta.source, actor=actor,
                )  # fmt: skip
            except (SourceError, ValueError):
                return None
            if not same_grid(self._signal.datasets.meta(out["dataset"]), meta):
                return None
            got.append(out["dataset"])
        self._ratios[dataset_id] = (got[0], got[1])
        return self._ratios[dataset_id]

    async def fetch_reference(
        self, dataset_id: str, baseline: str, cycles: int, tz: str, actor: str
    ) -> dict:
        """Fetch the reference baseline windows (same expr, step, source) through the cache.

        Alignment is compare_seasonal's (`cycle_shifts`): `previous` = the preceding windows,
        `day` / `week` = the same window on previous local calendar days / weeks in `tz`."""
        if baseline not in REFERENCE_SCHEMES:
            raise ValueError(
                f"unknown baseline {baseline!r}: use window (default), "
                + ", ".join(REFERENCE_SCHEMES)
            )
        scheme = REFERENCE_SCHEMES[baseline]
        if not 1 <= cycles <= DEFAULT_K[scheme]:
            raise ValueError(f"baseline_cycles for {baseline} must be 1..{DEFAULT_K[scheme]}")
        meta = self._signal.check(dataset_id, "analyze")
        if meta.derived:
            raise ValueError(
                f"{dataset_id} is filtered; analyze the raw series against a reference "
                f"(hint: analyze({meta.derived['from']}, baseline={baseline!r}))"
            )
        if self._query is None:
            raise ValueError("reference baselines need a source to fetch from")
        span = meta.end_ms - meta.start_ms + meta.step_ms
        shifts = cycle_shifts(meta.start_ms, scheme, cycles, tz, span, meta.step_ms)
        refs = []
        for j, sh in enumerate(shifts, 1):
            out = await self._query(
                meta.expr,
                start=str(meta.start_ms - sh),
                end=str(meta.end_ms - sh),
                step=format_duration(meta.step_ms),
                source=meta.source,
                actor=actor,
            )
            refs.append({"j": j, "shift_ms": sh, "dataset": out["dataset"]})
        return {
            "baseline": baseline, "tz": tz, "cycles": cycles, "refs": refs,
            "label": reference_label(baseline, cycles, span, tz),
        }  # fmt: skip

    def remember(self, dataset_id: str, ref: dict | None) -> None:
        self._last[dataset_id] = ref

    def last_reference(self, dataset_id: str) -> dict | None:
        return self._last.get(dataset_id)

    def run(
        self,
        dataset_id: str,
        start_ms: int | None = None,
        end_ms: int | None = None,
        ref: dict | None = None,
        now_ms: int | None = None,
    ) -> Run:
        """(prepared series, baseline (start, end, basis), diagnosis per series, per series the
        operating profile whose seasonal shape is the SPC centre)."""
        meta = self._signal.check(dataset_id, "analyze")
        base = (
            reference_baseline(meta, ref)
            if ref
            else resolve_baseline(meta, start_ms, end_ms, now_ms)
        )
        # the seasonal shape never sees the data being judged: the whole dataset is excluded
        shapes = (
            self._shapes(meta.source, meta.expr, meta.start_ms - meta.step_ms, meta.end_ms)
            if self._shapes
            else None
        )
        ref_ds = [r["dataset"] for r in sorted(ref["refs"], key=lambda r: -r["shift_ms"])] if ref else []  # fmt: skip
        # the departure test's longer baseline and clean spreads (mfox): a reference baseline is
        # its own longer baseline
        hist_ds = None if ref else self.history_of(dataset_id)
        pcounts = (
            self._counts(meta.source, meta.expr, meta.start_ms - meta.step_ms, meta.end_ms)
            if self._counts and not ref
            else None
        )
        siblings = {d: self.sibling_of(d) for d in [dataset_id, *ref_ds, *filter(None, [hist_ds])]}
        ratios = {d: self.ratio_of(d) for d in [dataset_id, *ref_ds]}
        key = (
            dataset_id, start_ms, end_ms, json.dumps(ref, sort_keys=True) if ref else None,
            (shapes.profile_id, shapes.computed_at_ms) if shapes else None,
            tuple(sorted((k, v) for k, v in siblings.items() if v)),
            tuple(sorted((k, v) for k, v in ratios.items() if v)),
            base, hist_ds, (pcounts.profile_id, pcounts.computed_at_ms) if pcounts else None,
        )  # fmt: skip
        if (hit := self._memo.get(key)) is not None:
            return hit

        def prepare(d: str, keep_constant: bool = False) -> Prepared:
            return self._signal._prepare(
                d, "analyze", SPECTRUM_CAP, allow_empty=True, sibling=siblings[d],
                min_points=MIN_DIAGNOSE_POINTS, ratio=ratios.get(d), keep_constant=keep_constant,
            )  # fmt: skip

        prep = prepare(dataset_id)
        refs = [prepare(d) for d in ref_ds]
        # a history of zeros is a longer zero baseline, not a constant series to skip (1qnq)
        hist = prepare(hist_ds, keep_constant=True) if hist_ds else None
        if hist is not None and hist.step_ms != prep.step_ms:
            hist = None  # coarsened differently: not the same steps
        # the history window's steps (the new-events claim's sibling coverage, 1qnq)
        h_window = (
            (hist.meta.end_ms - hist.meta.start_ms) // hist.step_ms + 1
            if hist is not None
            else None
        )
        scale = self._signal.events_scale(dataset_id, prep.step_ms)
        if prep.ratio is not None:  # the departure is tested on the numerator's events (wr6j)
            scale = events_per_step(prep.ratio["numerator"]["expr"], prep.step_ms)
        out: dict[str, Diagnosis] = {}
        used: dict[str, dict] = {}
        for sid, (labels, ts, y) in prep.series.items():
            try:
                sp = spectrum(ts, y, prep.step_ms, top=8) if ts.size >= MIN_POINTS else None
            except ValueError:
                sp = None
            mask = (ts >= base[0]) & (ts < base[1])
            reference = None
            if ref:
                parts = [r.series[sid] for r in refs if sid in r.series and r.step_ms == prep.step_ms]  # fmt: skip
                reference = (
                    np.concatenate([p[1] for p in parts]) if parts else np.zeros(0, np.int64),
                    np.concatenate([p[2] for p in parts]) if parts else np.zeros(0),
                )
            profile = None
            seas = shapes.for_labels(labels) if shapes else None
            if seas is not None and shapes is not None:
                at = np.r_[reference[0], ts] if reference is not None else ts
                profile = (seasonal_shape(seas, at - prep.step_ms // 2), shapes.cycle_s(seas))
            counts = exposure = None
            sibling = (prep.sibling_counts or {}).get(sid)
            if prep.ratio is not None and sid in prep.ratio["values"]:
                counts, exposure = prep.ratio["values"][sid]
                sibling = (ts, exposure)  # the traffic the errors are a share of
            history, history_zero = None, 0
            if hist is not None and sid in hist.series:
                history = hist.series[sid][1:]
                if (f := (hist.absent_zero or {}).get(sid)) is not None:
                    history_zero = f.lead + f.trail  # read as 0 from the live sibling
            elif hist is not None and hist.alive is not None and hist.present is not None:
                # a counter born in the range is absent from its whole history: 0 events where
                # its live sibling reported there (born_counters, 1qnq), else unknown
                alive = born_counters.absent_throughout(labels, sid, hist.present, hist.alive)
                if alive is not None:
                    history, history_zero = (alive, np.zeros(alive.size)), int(alive.size)
            pc = pcounts.for_labels(labels) if pcounts else None
            d = diagnose(
                ts, y, prep.step_ms, mask, sp, lambda v: f"{v:.3g}", iso, reference, profile,
                events_scale=scale, sibling=sibling, counts=counts, exposure=exposure,
                history=history, history_zero_steps=history_zero, profile_counts=(*pc, pcounts.step_ms) if pc and pcounts else None,
                history_window_steps=h_window, series_interval_ms=prep.meta.resolution_ms,
            )  # fmt: skip
            out[sid] = d
            if d.chart is not None and "profile" in d.chart.seasonal and shapes and seas:
                used[sid] = {
                    "profile": shapes.profile_id, "expr": shapes.expr, "model": seas.period,
                    "history": format_duration(shapes.history_ms),
                    "judged_hours_excluded": shapes.excluded_hours,
                }  # fmt: skip
        res = (prep, base, out, used)
        self._memo.put(key, res)
        return res

    # summary for Claude ------------------------------------------------------
    def summary(
        self,
        dataset_id: str,
        start_ms: int | None = None,
        end_ms: int | None = None,
        ref: dict | None = None,
        now_ms: int | None = None,
    ) -> dict:
        prep, base, diags, used = self.run(dataset_id, start_ms, end_ms, ref, now_ms)
        hist_ds = None if ref else self.history_of(dataset_id)
        eff = format_duration(prep.step_ms)
        caveats = list(prep.caveats)
        if future_range(prep.meta, now_ms):
            # telemetry-nerd-k9sn: part of the requested range doesn't exist yet; the default
            # baseline (resolve_baseline, above) already split over the observed span only
            caveats.append("future_range")
        series = []
        expected = (prep.meta.end_ms - prep.meta.start_ms) // prep.step_ms + 1
        for sid, d in diags.items():
            labels, ts, _ = prep.series[sid]
            item = self._series_summary(dataset_id, eff, base, labels, ts, d, used.get(sid))
            if (missing := expected - int(ts.size)) > 0:
                item["variation"].append(sources.item(
                    sources.MEASUREMENT, f"{missing} of {expected} steps without data (never "
                    "filled: run rules break there, EWMA/CUSUM decay across them)",
                    missing_steps=missing,
                ))  # fmt: skip
            if (zero := absent_as_zero(prep, sid, self.sibling_of(dataset_id))) is not None:
                c = d.chart
                if c is not None and c.mode == "insufficient_data" and c.baseline.any() and not np.any(prep.series[sid][2][c.baseline]):  # fmt: skip
                    zero["spc"] = (
                        "the baseline saw no events (all 0): there is no common-cause envelope "
                        "to chart against; any event after it departs from zero: "
                        "stability.departure tests it on the event counts, and level shifts "
                        "carry the special cause"
                    )
                elif d.departure is not None and not d.departure.zero_baseline:
                    zero["spc"] = (
                        "the baseline is mostly zero (over half its steps without events: MAD "
                        "sigma 0): there is no common-cause envelope to chart against; "
                        "stability.departure compares the judged event rate with the "
                        "baseline's on the event counts"
                    )
                item["absent_as_zero"] = zero
                item["variation"].append(sources.item(
                    sources.MEASUREMENT, f"{zero['steps']} steps without this series read as 0 "
                    "events: " + born_counters.ASSUMPTION, caveat=born_counters.CAVEAT,
                    steps=zero["steps"],
                ))  # fmt: skip
            dep = d.departure
            if (
                dep is not None
                and dep.needs_longer_baseline
                and "departure" in item.get("stability", {})
            ):
                item["stability"]["departure"]["longer_baseline"] = longer_baseline(
                    prep.meta, dep, base[1]
                )
            dep_w = item.get("stability", {}).get("departure") or {}
            if hist_ds and (h := dep_w.get("history")):
                h["dataset"] = hist_ds  # the baseline-history dataset analyze fetched (hczp)
            if item["verdict"] == "insufficient_data" and (hint := window_hint(prep.meta)):
                item["hint"] = hint
            series.append(item)
            add_caveats(caveats, d.caveats)
        for sk in prep.skipped:
            series.append({
                "labels": sk["labels"], "verdict": "insufficient_data",
                "reasons": [f"skipped: {sk['reason']}"],
                **({"hint": sk["hint"]} if sk.get("hint") else {}),
            })  # fmt: skip
        baseline: dict = {"start": iso(base[0]), "end": iso(base[1]), "basis": base[2]}
        ratio = None
        if prep.ratio is not None:
            ratio = {k: v for k, v in prep.ratio.items() if k != "values"} | {
                "computed": "from its parts: numerator / denominator at each step where the "
                "denominator > 0, the numerator read as 0 outside its observed lifetime there "
                "(PromQL's division drops the steps where the numerator series does not exist)",
                "assumption": born_counters.RATIO_ASSUMPTION,
            }
        if ref:
            baseline |= {
                "kind": "reference",
                "windows": reference_windows(prep.meta, ref),
                "note": "fetched separately; every point of the dataset is judged",
            }
        return {
            "dataset": dataset_id,
            "effective_step": eff,
            "baseline": baseline,
            "series": series,
            **({"ratio": ratio} if ratio else {}),
            **({"conditions": prep.conditions} if prep.conditions else {}),
            "caveats": caveats,
            # spec §5.4: dataset-wide measurement-system items; per series in series[].variation
            "variation": sources.measurement_items(prep.caveats + measurement_caveats(prep.meta)),
            "draw": f'show("{dataset_id}", question, mark="spc"'
            + ("" if base[2] != "stated" else ", windows=[the baseline]")
            + ")"
            + (" (uses this reference baseline)" if ref else ""),
        }

    @staticmethod
    def _series_summary(dataset_id, eff, base, labels, ts, d: Diagnosis, profile=None) -> dict:
        def ev(name, value, interval, method, source=None, **params):
            return statistic(
                dataset_id, name, sig(value), sig_pair(interval), method,
                {"step": eff, "n": d.n, "n_eff": sig(d.n_eff, 3), **params}, source=source,
            )  # fmt: skip

        out: dict = {
            "labels": labels,
            "verdict": d.verdict,
            "also": d.also,
            "reasons": d.reasons,
            "n": d.n,
            # spec §5.4: each finding labelled common cause / special cause / measurement
            # system / undetermined (measurement items from this series' caveats)
            "variation": d.variation + sources.measurement_items(d.caveats),
        }
        # principle 19 (09qv.3): what the verdict's models needed; in full when one is not met
        # or not testable, else by name (the payload stays small)
        if any(c.met is not True for c in d.conditions):
            out["conditions"] = [_condition_wire(c) for c in d.conditions]
        elif d.conditions:
            out["conditions_met"] = [c.name for c in d.conditions]
        if d.trend is None:  # too few points: nothing else was computed
            return out
        out |= {
            "n_eff": sig(d.n_eff, 3),
            "autocorrelation_time_steps": sig(d.tau, 3),
            "structure": d.model,
        }
        periods = []
        for pk, pr in zip(d.peaks, d.periods, strict=True):
            p_s = pk.period_ms / 1000
            interval = [sig(pk.lo_ms / 1000), sig(pk.hi_ms / 1000)]
            periods.append({
                "period": human_period(p_s), "period_s": sig(p_s), "interval_s": interval,
                "power": sig(pr.power, 3), "fap_red_noise": sig(pr.fap, 2),
                "evidence": ev(
                    "dominant_period", p_s, interval,
                    "Lomb-Scargle peak, half-power width; confirmed against AR(1) red noise",
                    source=COMMON, fap=pr.fap, phi_background=sig(pr.phi, 3),
                ),
            })  # fmt: skip
        out["frequency"] = {
            "periods": periods,
            "white_noise_candidates_rejected": len(d.candidates) - len(d.peaks),
        }
        tr = d.trend
        trend = {
            "change_over_range": sig(tr.change), "interval": sig_pair(tr.change_interval),
            "per_hour": sig(tr.slope_per_h), "significant": tr.significant,
        }  # fmt: skip
        if "drifting" in [d.verdict, *d.also]:
            trend["evidence"] = ev(
                "trend_change_over_range", tr.change, tr.change_interval,
                "OLS slope x range, SE inflated by sqrt(tau) of residuals, 99% t interval",
                source=SPECIAL,
            )  # fmt: skip

        def shift_wire(s, source: str) -> dict:
            if s.exact:  # between exactly constant segments (eh0f): no noise model
                # p: the typical model's (the held value is the level: 0); p_cautious: the
                # held-level bound the label rests on (09qv.8)
                return {
                    "at": iso(s.ts_ms), "delta": sig(s.delta), "interval": sig_pair(s.interval),
                    "sigma_units": None, "p": 0.0, "p_cautious": sig(s.p_cautious, 2),
                    "exact": True, "flickers": s.flickers, "label_rests_on": "held_level",
                    "n_before": s.n_before, "n_after": s.n_after, "source": source,
                }  # fmt: skip
            # both models (principle 16): p the point model, p_cautious the label's
            return {
                "at": iso(s.ts_ms), "delta": sig(s.delta), "interval": sig_pair(s.interval),
                "sigma_units": sig(abs(s.delta) / d.sigma_within, 3) if d.sigma_within else None,
                "p": sig(s.p, 2), "p_cautious": sig(s.p_cautious, 2),
                "label_rests_on": "held_level" if s.held else "cautious",
                "n_before": s.n_before, "n_after": s.n_after, "source": source,
            }  # fmt: skip

        def shift_evidence(s, source: str) -> dict:
            if s.exact:
                return ev(
                    "level_shift", s.delta, s.interval, EXACT_STEP_METHOD, source=source,
                    at=iso(s.ts_ms), exact=True, flickers=s.flickers,
                    p_cautious=sig(s.p_cautious, 2),
                )  # fmt: skip
            return ev(
                "level_shift", s.delta, s.interval,
                SHIFT_METHOD_SHORT + ("; " + HELD_LEVEL_METHOD if s.held else ""),
                source=source, at=iso(s.ts_ms), p=sig(s.p_cautious, 2),
                p_point_model=sig(s.p, 2),
            )  # fmt: skip

        shifts = []
        for s in d.shifts:
            src = shift_source(s)
            item = shift_wire(s, src)
            if d.model == "step":
                item["evidence"] = shift_evidence(s, src)
            shifts.append(item)
        stability = {"trend": trend, "shifts": shifts, "sigma_within": sig(d.sigma_within)}
        if d.shifts_undetermined:
            # material, significant under the point model only: "a shift under the point AR(1)
            # model (p), not under the cautious one (p_cautious)", never a special cause
            stability["shifts_undetermined"] = [
                shift_wire(s, UNDETERMINED) | {"evidence": shift_evidence(s, UNDETERMINED)}
                for s in d.shifts_undetermined
            ]
        if any(
            "evidence" in x and not x.get("exact")
            for x in [*shifts, *stability.get("shifts_undetermined", [])]
        ):
            stability["shift_method"] = SHIFT_METHOD  # once per series; each evidence refers here
        if d.departure is not None:
            stability["departure"] = _departure_wire(d.departure, ev)
        if d.new_events is not None:
            stability["new_events"] = _new_events_wire(d.new_events, ev)
        if d.excursion is not None:
            stability["excursion"] = _excursion_wire(d.excursion, ev)
        if d.kpss is not None:
            stability["kpss"] = {
                "stat": sig(d.kpss.stat, 3),
                "p": "> 0.1" if d.kpss.p_upper >= 0.1 else f"<= {d.kpss.p_upper:g}",
                "lags": d.kpss.lags,
            }
        if d.variance is not None:
            stability["variance_ratio_last_first_third"] = {
                "value": sig(d.variance.ratio, 3), "interval": sig_pair(d.variance.interval),
            }  # fmt: skip
        out["stability"] = stability
        out["spc"] = SeriesDiagnostics._spc_summary(d, base, ts, ev, profile)
        sh = d.shape
        if sh is not None:
            out["shape"] = {
                "skew": [sig(sh.skew, 3), *sig_pair(sh.skew_interval)],
                "excess_kurtosis": [sig(sh.excess_kurtosis, 3), *sig_pair(sh.kurtosis_interval)],
                "zeros": sh.zeros, "zero_share_interval": sig_pair(sh.zero_share_interval),
                "bimodality_coefficient": sig(sh.bimodality, 3), "flags": sh.flags,
            }  # fmt: skip
        if d.caveats:
            out["caveats"] = d.caveats
        return out

    @staticmethod
    def _spc_summary(d: Diagnosis, base, ts, ev, profile=None) -> dict:
        c = d.chart
        if c is None or c.mode == "insufficient_data":
            out = {"mode": "insufficient_data", "reason": c.reason if c else None}
            if d.departure is not None:  # rfv: the event counts are judged instead
                out["judged_by"] = (
                    "stability.departure: the baseline's events are too sparse for control "
                    "limits, so the judged event rate is compared with the baseline's (exact "
                    "conditional two-rate test, Poisson and clustered models); show(mark='spc') "
                    "draws it as a count chart: events per step, the baseline rate and an exact "
                    "upper limit per judged step under each model"
                )
            return out
        bwin = [iso(base[0]), iso(base[1])]
        nb = {"n": c.n_baseline, "n_eff": sig(c.n_eff_baseline, 3)}  # not the series'
        # level + seasonal: the centre at rest (a separate reference is not in c.centre)
        level = float(np.nanmedian(c.centre[c.baseline])) if c.baseline.any() else c.level
        detectors = {
            name: {
                "count": det.count, "of": det.opportunities, "expected": sig(det.expected, 3),
                **({"p": sig(det.p, 2)} if det.p is not None else {}),
                **({"source": src} if (src := detector_source(c, name)) else {}),
            }
            for name, det in c.detectors.items()
        }  # fmt: skip
        viol = c.violations()
        vsrc = violation_sources(c, d.shifted_from)
        first = [
            {"t": iso(int(ts[i])), "rules": rules, "source": vsrc[i]}
            for i, rules in list(viol.items())[:MAX_VIOLATIONS_LISTED]
        ]
        return {
            "mode": c.mode,
            "baseline": nb,
            "centre": {
                "value": sig(level), "interval": sig_pair(c.centre_interval),
                "seasonal_periods_s": [sig(p) for p in c.seasonal_periods_s],
                "seasonal": c.seasonal,
                **({"seasonal_profile": profile} if profile else {}),
                "evidence": ev(
                    "spc_centre_line", level, c.centre_interval,
                    "baseline median" + (
                        " of y minus the operating profile's seasonal shape (re-fitted without "
                        "the judged hours)" if profile else ""
                    ) + ", 99% interval from n_eff; centre of the common-cause envelope",
                    source=COMMON, baseline=bwin, **nb,
                ),
            },
            "sigma": {
                "value": sig(c.sigma), "interval": sig_pair(c.sigma_interval),
                "evidence": ev(
                    "spc_sigma", c.sigma, c.sigma_interval,
                    "1.4826 MAD of baseline deviations (marginal), 99% interval from n_eff; the "
                    "common-cause scale", source=COMMON, baseline=bwin, **nb,
                ),
            },
            "limits_3sigma": [sig(level - 3 * c.sigma), sig(level + 3 * c.sigma)],
            "envelope": {"source": COMMON, "meaning": sources.MEANING[COMMON]},
            "lag1_phi": sig(c.phi, 3),
            # 09qv.7: the deciding detectors' model of the marginal (normal, or distribution-
            # free when the baseline's tails or resolution fail marginal_near_normal)
            "marginal": c.marginal,
            **({"marginal_method": c.method} if c.method else {}),
            "in_control": c.in_control,
            "outside_limits": {
                "count": c.outside.count, "of": c.outside.opportunities,
                "expected": sig(c.outside.expected, 3),
                **({"source": src} if (src := detector_source(c, "outside_limits")) else {}),
                "rate_interval": sig_pair(c.outside.rate_interval) if c.outside.rate_interval else None,
            } if c.outside else None,
            "detectors": detectors,
            "settings": {
                "ewma": f"lambda {EWMA_LAMBDA}, L {EWMA_L}", "cusum": f"k {CUSUM_K}, h {CUSUM_H}",
                "arl0": {k: sig(v, 3) for k, v in c.arl0.items()},
                "arl_1sigma_shift": {k: sig(v, 3) for k, v in c.arl_1sigma.items()},
                "gaps": GAP_HANDLING,
            },
            "first_violations": first,
        }  # fmt: skip

    # panel payload -------------------------------------------------------------
    def panel(
        self, dataset_id: str, start_ms: int | None, end_ms: int | None, ref: dict | None = None
    ) -> dict:
        prep, base, diags, used = self.run(dataset_id, start_ms, end_ms, ref)
        series = []
        caveats = list(prep.caveats)
        for sid, d in diags.items():
            labels, ts, y = prep.series[sid]
            c = d.chart
            item = {
                "id": sid,
                "labels": labels,
                "ts": [int(t) for t in ts],
                "value": [sig(v, 6) for v in y],
                "verdict": d.verdict,
                "also": d.also,
                "n": d.n,
            }
            cc = (
                count_chart(d.departure)
                if (c is None or c.mode == "insufficient_data") and d.departure is not None
                else None
            )
            if cc is not None and d.departure is not None:  # i9wz: no envelope, counts judged
                numerator = prep.ratio is not None and sid in prep.ratio["values"]
                item |= _count_wire(d.departure, cc, ts, numerator)
                if (ne := d.new_events) is not None:  # 1qnq: new since the history window
                    item["counts"]["new_events"] = {
                        "status": ne.status, "source": ne.source,
                        "first_event_ms": ne.first_ts_ms, "history_steps": ne.history_steps,
                        "p_clustered": sig(ne.p_clustered, 2),
                    }  # fmt: skip
                item["reason"] = c.reason if c else d.reasons[0]
            elif c is None or c.mode == "insufficient_data":
                item |= {"mode": "insufficient_data", "reason": c.reason if c else d.reasons[0]}
            else:
                vsrc = violation_sources(c, d.shifted_from)
                item |= {
                    "mode": c.mode,
                    "centre": [sig(v, 6) for v in c.centre],
                    "sigma": sig(c.sigma, 6),
                    "n_baseline": c.n_baseline,
                    "n_eff_baseline": sig(c.n_eff_baseline, 3),
                    # limit uncertainty (99%, from the baseline's n_eff): the level's interval
                    # and sigma's; the drawn limits inherit both
                    "level": sig(c.level, 6),
                    "centre_interval": sig_pair(c.centre_interval),
                    "sigma_interval": sig_pair(c.sigma_interval),
                    "seasonal": c.seasonal,
                    **({"seasonal_profile": used[sid]} if sid in used else {}),
                    "marginal": c.marginal,
                    "in_control": c.in_control,
                    # spec §5.4: each signal's source (special cause, common-cause false
                    # alarm, or undetermined)
                    "violations": [
                        {
                            "ts": int(ts[i]),
                            "value": sig(float(y[i]), 6),
                            "rules": rules,
                            "source": vsrc[i],
                        }
                        for i, rules in c.violations().items()
                    ],
                }
            add_caveats(caveats, d.caveats)
            series.append(item)
        return {
            "kind": "spc",
            "effective_step_ms": prep.step_ms,
            "baseline": {
                "start_ms": base[0],
                "end_ms": base[1],
                "basis": base[2],
                "kind": "reference" if ref else "window",
            },
            "series": series,
            "skipped": prep.skipped,
            "caveats": caveats,
        }


def _count_wire(dep: Departure, cc, ts: np.ndarray, numerator: bool) -> dict:
    """show(mark='spc')'s count chart (i9wz): an event-count series whose baseline is all or
    mostly zero has no control limits; its events per step are drawn against the baseline rate
    and an exact upper limit per judged step under each of the departure test's two models
    (the departure's own D). `numerator`: the events are a ratio's numerator's."""

    def nums(a, digits=6):
        return [None if not np.isfinite(v) else sig(float(v), digits) for v in a]

    def whole(a):
        return [None if not np.isfinite(v) else int(v) for v in a]

    flagged = cc.flagged()
    return {
        "mode": "counts",
        "in_control": cc.in_control,
        "counts": {
            "events": nums(cc.events),
            "expected": nums(cc.expected),
            "upper_poisson": whole(cc.upper_poisson),
            "upper_clustered": whole(cc.upper_clustered),
            "units": "numerator events per step" if numerator else "events per step",
            "alpha_step": sig(cc.alpha_step, 3),
            "alpha": cc.alpha,
            "dispersion": sig(dep.dispersion, 3),
            "dispersion_source": dep.dispersion_source,
            "baseline_events": dep.baseline_events,
            "n_baseline": dep.n_baseline,
            "n_judged": dep.n_judged,
            "events_judged": dep.events,
            "p": sig(dep.p, 2),
            "p_clustered": sig(dep.p_clustered, 2),
            "source": dep.source,
            "status": dep.status,
            "summary": dep.describe(lambda v: f"{v:.3g}"),
            "method": COUNT_METHOD,
        },
        "violations": [
            {
                "ts": int(ts[i]),
                "value": sig(float(cc.events[i]), 6),
                "rules": [ABOVE_CLUSTERED if src == SPECIAL else ABOVE_POISSON],
                "source": src,
            }
            for i, src in sorted(flagged.items())
        ],
    }


def _departure_wire(dep: Departure, ev: Callable[..., dict]) -> dict:
    """analyze's `stability.departure`: both models, the label resting on the clustered one,
    and the applicability conditions it checked (principle 19)."""
    src = dep.source
    models = {
        "poisson": {"p": sig(dep.p, 2), "assumes": "independent events"},
        "clustered": {
            "p": sig(dep.p_clustered, 2),
            "dispersion": sig(dep.dispersion, 3),
            "dispersion_source": dep.dispersion_source,
            "dispersion_judged": sig(dep.dispersion_judged, 3),
            "dispersion_baseline": (
                sig(dep.dispersion_baseline, 3) if dep.dispersion_baseline else None
            ),
            "dispersion_sibling": (
                sig(dep.dispersion_sibling, 3) if dep.dispersion_sibling else None
            ),
            "dispersion_history": _spread_wire(dep.spread_history),
            "dispersion_profile": _spread_wire(dep.spread_profile),
            "dispersion_baseline_spread": _spread_wire(dep.spread_baseline),
            "clusters": sig(dep.clusters, 3),
            **({"p_range_baseline": sig(dep.p_range, 2)} if dep.p_range is not None else {}),
            "assumes": "events in independent clusters with the stated dispersion, "
            "clusters shorter than the judged time range",
        },
    }
    history = None
    if dep.n_history:
        history = {
            "start": iso(dep.history_start_ms) if dep.history_start_ms is not None else None,
            "steps": dep.n_history, "events": dep.history_events, "used": True,
            "note": "the series' own earlier history at the same step: part of the baseline "
            "(n_baseline, baseline_events include it) and a spread clean of the judged steps",
            **({"absent_as_zero": dep.history_zero_steps, "absent_note": (
                "steps where the series (a counter born on its first event) is absent and its "
                "live sibling reports, read as 0 events (" + born_counters.ASSUMPTION + ")"
            )} if dep.history_zero_steps else {}),
        }  # fmt: skip
    elif (hc := dep.history_check) is not None:
        history = {
            "start": iso(hc.history_start_ms), "steps": hc.history_steps,
            "events": hc.history_events, "used": False,
            "not_used": hc.describe(),
            "check": {
                "recent_steps": hc.recent_steps, "recent_events": hc.recent_events,
                "earlier_steps": hc.earlier_steps, "earlier_events": hc.earlier_events,
                "dispersion": sig(hc.dispersion, 3), "p": sig(hc.p, 2),
            },
            "note": "the series' own earlier history at the same step, not part of the baseline "
            "(n_baseline, baseline_events) nor a spread: its rate is not the range baseline's",
        }  # fmt: skip
    return {
        "at": iso(dep.ts_ms), "events": dep.events, "mean": sig(dep.mean),
        "interval": sig_pair(dep.interval), "p": sig(dep.p, 2),
        "p_clustered": sig(dep.p_clustered, 2), "models": models,
        "label_rests_on": "clustered",
        "summary": dep.describe(lambda v: f"{v:.3g}"),
        "n_baseline": dep.n_baseline, "n_judged": dep.n_judged,
        "baseline_events": dep.baseline_events, "baseline_mean": sig(dep.baseline_mean),
        **({"history": history} if history else {}),
        "status": dep.status,
        "source": src,
        **({"conditions": [_condition_wire(c) for c in dep.conditions]} if dep.conditions else {}),
        **({"insufficient": {
            "condition": f.name, "required": f.required, "observed": f.observed,
        }} if (f := dep.failed) is not None else {}),
        "evidence": ev(
            "departure_from_zero" if dep.zero_baseline else "departure_from_sparse_baseline",
            dep.mean, dep.interval, DEPARTURE_METHOD,
            source=src, at=iso(dep.ts_ms), p=dep.p, p_poisson=dep.p,
            p_clustered=dep.p_clustered, dispersion=sig(dep.dispersion, 3),
            dispersion_source=dep.dispersion_source, events=dep.events,
            n_baseline=dep.n_baseline, n_judged=dep.n_judged,
            baseline_events=dep.baseline_events, history_steps=dep.n_history,
            **({"history_not_used": True} if dep.history_check is not None else {}),
            **({"insufficient": dep.failed.name} if dep.failed is not None else {}),
        ),
    }  # fmt: skip


def _condition_wire(c: Condition) -> dict:
    """An applicability condition (principle 19): met null = not testable here."""
    return {"condition": c.name, "required": c.required, "observed": c.observed, "met": c.met}


def _new_events_wire(ne: NewEvents, ev: Callable[..., dict]) -> dict:
    """analyze's `stability.new_events` (1qnq): a counter born in the range, absent from its
    history where its live sibling reports; are its events new since the history window? Not
    dated within the range."""
    src = ne.source
    return {
        "status": ne.status, "source": src,
        "claim": "the events began after the history window, at or before the first event in "
        "the range (onset not dated within the range)",
        "first_event": iso(ne.first_ts_ms),
        "history": {"start": iso(ne.history_start_ms), "steps": ne.history_steps, "events": 0},
        "events": ne.events, "n_judged": ne.n_judged, "n_baseline": ne.n_baseline,
        "baseline_events": ne.baseline_events,
        "p": sig(ne.p, 2), "p_clustered": sig(ne.p_clustered, 2),
        "models": {
            "poisson": {"p": sig(ne.p, 2), "assumes": "independent events"},
            "clustered": {
                "p": sig(ne.p_clustered, 2), "dispersion": sig(ne.dispersion, 3),
                "dispersion_source": ne.dispersion_source, "clusters": sig(ne.clusters, 3),
                "assumes": "events in independent clusters with the stated dispersion, "
                "clusters shorter than the judged time range",
            },
        },
        "label_rests_on": "clustered",
        "summary": ne.describe(iso),
        "conditions": [_condition_wire(c) for c in ne.conditions],
        **({"insufficient": {
            "condition": f.name, "required": f.required, "observed": f.observed,
        }} if (f := ne.failed) is not None else {}),
        "evidence": ev(
            "new_events", ne.mean, ne.interval, NEW_EVENTS_METHOD, source=src,
            first_event=iso(ne.first_ts_ms), p=ne.p, p_poisson=ne.p, p_clustered=ne.p_clustered,
            dispersion=sig(ne.dispersion, 3), dispersion_source=ne.dispersion_source,
            events=ne.events, history_steps=ne.history_steps, n_judged=ne.n_judged,
            **({"insufficient": f.name} if f is not None else {}),
        ),
    }  # fmt: skip


def _spread_wire(sp) -> dict | None:
    """A clean spread (`Spread`): the D used (its upper bound) and what it rests on."""
    if sp is None:
        return None
    return {
        "upper": sig(sp.upper, 3), "estimate": sig(sp.estimate, 3),
        "clusters": sig(sp.clusters, 3), "steps": sp.n, "events": sp.events,
        "window_steps": sp.window, "confidence": DISPERSION_CONFIDENCE,
    }  # fmt: skip


def _excursion_wire(ex: Excursion, ev: Callable[..., dict]) -> dict:
    """analyze's `stability.excursion`: both models, the label resting on the cautious one."""
    src = ex.status

    def model(m, noise: str, sources_: str) -> dict:
        return {
            "p": sig(m.p, 2), "sigma": sig(m.sigma), "sigma_used": sig(m.sigma_used),
            "tau": sig(m.tau, 3), "noise": noise, "assumes": sources_,
        }  # fmt: skip

    return {
        "start": iso(ex.start_ms), "end": iso(ex.end_ms), "points": ex.points,
        "returned": ex.returned, "mean": sig(ex.mean), "baseline_median": sig(ex.centre),
        "delta": sig(ex.delta), "interval": sig_pair(ex.interval),
        **({"ratio": sig(ex.mean / ex.centre, 3)} if ex.centre > 0 else {}),
        "p": sig(ex.p, 2), "p_cautious": sig(ex.p_cautious, 2),
        "models": {
            "baseline": model(
                ex.baseline, "normal",
                "sigma and autocorrelation of the baseline deviations only",
            ),
            "cautious": model(
                ex.cautious, "Student t4 (heavy tails)",
                "sigma and autocorrelation also from the residuals outside the run",
            ),
        },
        "label_rests_on": "cautious", "runs_scanned": ex.runs,
        "n_baseline": ex.n_baseline, "n_judged": ex.n_judged, "source": src,
        "evidence": ev(
            "excursion", ex.delta, ex.interval, EXCURSION_METHOD, source=src,
            start=iso(ex.start_ms), end=iso(ex.end_ms), points=ex.points,
            p=ex.p_cautious, p_baseline_model=ex.p, p_cautious=ex.p_cautious,
            baseline_median=sig(ex.centre), mean=sig(ex.mean),
            n_baseline=ex.n_baseline, n_judged=ex.n_judged,
        ),
    }  # fmt: skip
