"""The exact level model (09qv.4, 09qv.29): a value held at one constant through the reference,
then held at another. Pure numpy, no I/O.

A noise model (a Student-t prediction interval, a control chart, the excursion test) needs the
reference to show noise; a reference held at one value shows none (principle 19's noise_floor
fails there). A value that sat at exactly one constant and then holds at exactly another has
still changed: not a statistical finding, a fact of the readings. This model claims that
(principle 19: another model that applies, and the result says which) and reports the size;
materiality is not its question.

Two models of what produced it (principle 16), the label on the cautious one:

- typical: the reference's value is the process's level; any held change is a change (p = 0);
- cautious: the process changes level at random times (an autoscaler's replica count, a slowly
  wandering value read through a coarse resolution), rarely enough that the reference saw no
  change. With changes at an unknown rate l per reading, the reference holding through B
  readings and a change starting at one of S judged readings, then holding R, has probability
  at most e^(-l (B + R - 1)) l S <= S / (e (B + R - 1)) whatever l is (`p_cautious`; as 1qnq's
  new-events claim bounds a rare episodic process). Special cause only when that bound is
  under alpha: for one possible start (S = 1: a 3-reading run right after the reference) a
  reference of >= 35 readings; a 60-step window after 4 x 60 reference steps (S = 58): ~9%, an
  exact change but undetermined. Measured on rounded AR(1) noise (phi 0-0.97, sd 0.1-0.5 of the
  resolution, tests/unit/test_exact_level.py): the changed share stays under the bound.

Not applied when the reference reads any other value, even a single flicker: the reading is
then seen to move, the rarity of a held run depends on how it moves, and the noise model (with
the resolution's floor, `verdicts.noise_floor`) judges it (tolerating flickers raised the
changed share of the stationary nulls ~1.5x: 13 -> 21%, 3.4 -> 5.1%). Used by binding verdicts
(`judge_values`), the seasonal comparison (`compare`) and analyze (`diagnose`).
"""

from __future__ import annotations

import math
from dataclasses import dataclass

import numpy as np

from telemetry_nerd.analysis.conditions import Condition
from telemetry_nerd.analysis.stability import EXACT_RTOL, MIN_SEGMENT

EXACT_LEVEL = "exact_level"
#: a held run: at least this many consecutive readings at one value other than the reference's;
#: shorter runs are blips (insufficient data on a constant reference: no model judges them)
EXACT_MIN_RUN = 3
#: the reference holds at least this many readings for a change to be stated (as exact_steps'
#: segments); its label needs more (`p_cautious`)
EXACT_MIN_REFERENCE = MIN_SEGMENT

EXACT_LEVEL_METHOD = (
    f"exact level model (no noise model): every reference reading at one value (>= {EXACT_MIN_REFERENCE}), then "
    f">= {EXACT_MIN_RUN} consecutive judged readings at one other value: the held level changed by the "
    "stated size. Typical model: the reference's value is the level (p = 0). Cautious model: "
    "the level changes at random times, rarely enough that the reference saw none: p <= S / (e "
    "(B + R - 1)) for B reference readings and a run of R from one of S possible starts, at any "
    "rate of change; the label rests on it. Assumes the readings are the value (a gauge "
    "refreshed less often than the series interval reads as held: 09qv.8)"
)


HELD_LEVEL_METHOD = (
    "held-level model (09qv.8): the segments hold their levels (most readings exactly at them: "
    "a held or quantised gauge, so the variation is the level's changes, not noise around it, "
    "and a noise model's sigma would come from a few off readings). Typical: the readings' "
    "change is the level's (the CUSUM p, or p = 0 between exactly constant segments). "
    "Cautious: the level changes at random times, rarely; a change after B held readings, held "
    ">= R = 8 more, at one of S possible readings (the judged points when it lies in them, "
    "else the whole range), has P <= S / (e (B + R - 1)) at any rate of change, Bonferroni "
    "over the shifts found; the label rests on it (as the exact level model's)"
)


def held_level_bound(starts: float, held: float, run: float) -> float:
    """The cautious held-level bound (09qv.4 / 09qv.8): a level changing at random times at an
    unknown rate l per reading, held through `held` readings, then changing at one of `starts`
    possible readings and holding `run`: P <= max over l of S l e^(-l (B + R - 1)) =
    S / (e (B + R - 1))."""
    return min(1.0, starts / (math.e * max(held + run - 1, 1.0)))


@dataclass(frozen=True)
class ExactLevel:
    """The exact level model's result. `status`: changed (a held run at another value),
    no_change (every judged reading at the reference's value), insufficient (a failed
    condition: the reference too short for a change, or now differs only by blips). `start` /
    `end`: the first held run (judged indices, end exclusive); `to_end`: it lasts to the last
    judged reading; `p_cautious`: the cautious model's bound (changed only)."""

    reference: float
    reference_n: int  # reference steps
    status: str
    conditions: tuple[Condition, ...]
    value: float | None = None
    start: int | None = None
    end: int | None = None
    to_end: bool = False
    #: the run starts at the first judged reading: the change may have begun before the
    #: judged steps (in the gap since the reference)
    from_start: bool = False
    p_cautious: float = math.nan
    #: steps per reading (> 1: the series interval is coarser than the step; runs and the
    #: reference counted in readings; caveat sample_and_hold)
    interval_steps: float = 1.0

    @property
    def delta(self) -> float:
        return math.nan if self.value is None else self.value - self.reference

    @property
    def run(self) -> int:
        return 0 if self.start is None or self.end is None else self.end - self.start

    @property
    def failed(self) -> Condition | None:
        return next((c for c in self.conditions if c.met is False), None)

    def special(self, alpha: float) -> bool:
        """The change holds under the cautious model (principle 16)."""
        return self.status == "changed" and self.p_cautious < alpha

    @property
    def caveats(self) -> list[str]:
        return ["sample_and_hold"] if self.interval_steps > 1 else []

    def describe(self, fmt=lambda v: f"{v:.6g}") -> str:
        ref = f"the reference at {fmt(self.reference)} in all {self.reference_n} steps"
        hold = (
            f"; the series interval spans {self.interval_steps:.3g} steps (each reading held "
            "over several: runs counted in readings)"
            if self.interval_steps > 1
            else ""
        )
        if self.status == "changed":
            return (
                f"exact level change {fmt(self.delta)} ({fmt(self.reference)} -> "
                f"{fmt(self.value)}): {ref}, then {self.run} consecutive judged steps at "
                f"{fmt(self.value)}{' to the end' if self.to_end else ''}; exact level model "
                "(no noise model): p = 0 if the reference's value is the level; allowing level "
                "changes at random times, rare enough that the reference saw none, "
                f"p <= {self.p_cautious:.2g}{hold}"
            )
        if self.status == "no_change":
            return f"exact: {ref} and every judged step at it (no model needed){hold}"
        c = self.failed
        assert c is not None
        return (
            f"{ref}; the exact level model does not apply ({c.name}: requires {c.required}; "
            f"observed {c.observed}){hold}"
        )


def exact_level(
    refs: list[np.ndarray], now: np.ndarray, interval_steps: float = 1.0, gap_steps: int = 0
) -> ExactLevel | None:
    """The exact level model on reference windows `refs` and the judged steps `now` (per step,
    NaN where missing). None when the reference reads more than one value (or nothing): the
    model does not apply and says nothing (a noise model judges). `interval_steps`: the series
    interval in steps (> 1: each reading spans several steps). `gap_steps`: unobserved steps
    between the reference and now (day / week references): a run from the first judged reading
    may have begun anywhere in them, so they count as possible starts (S)."""
    vals = [np.asarray(r, float) for r in refs]
    allv = np.concatenate([v[np.isfinite(v)] for v in vals]) if vals else np.array([])
    y = np.asarray(now, float)
    seen = np.isfinite(y)
    if allv.size == 0 or not seen.any():
        return None
    c = float(allv[0])
    tol = EXACT_RTOL * max(1.0, float(np.max(np.abs(allv))), float(np.max(np.abs(y[seen]))))
    if np.any(np.abs(allv - c) > tol):
        return None
    hold = max(1.0, float(interval_steps))
    n_ref = int(allv.size)
    need_ref = math.ceil(EXACT_MIN_REFERENCE * hold)
    need_run = math.ceil(EXACT_MIN_RUN * hold)
    ref_cond = Condition(
        "reference_constant",
        f"every reference reading at one value, >= {need_ref} steps ({EXACT_MIN_REFERENCE} "
        "readings) for a change", f"{n_ref} steps, all at {c:.6g}", n_ref >= need_ref,
    )  # fmt: skip
    off = seen & (np.abs(y - c) > tol)
    if not off.any():  # no change: nothing to state, no length needed
        return ExactLevel(
            c, n_ref, "no_change",
            (Condition(ref_cond.name, ref_cond.required, ref_cond.observed, True),),
            interval_steps=hold,
        )  # fmt: skip
    # the first run of >= need_run consecutive steps at one value other than the reference's
    best: tuple[int, int] | None = None
    longest, i, n = 0, 0, y.size
    while i < n:
        if not off[i]:
            i += 1
            continue
        j = i + 1
        while j < n and off[j] and abs(y[j] - y[i]) <= tol:
            j += 1
        longest = max(longest, j - i)
        if best is None and j - i >= need_run:
            best = (i, j)
        i = j
    held = f">= {need_run} consecutive judged steps at one value other than the reference's"
    if best is None:
        conds = (ref_cond, Condition(
            "now_held", held, f"longest run off the reference's value {longest} step(s): blips",
            False,
        ))  # fmt: skip
        return ExactLevel(c, n_ref, "insufficient", conds, interval_steps=hold)
    a, b = best
    v = float(y[a])
    conds = (
        ref_cond,
        Condition("now_held", held, f"{b - a} steps at {v:.6g}", True),
        Condition(
            "change_size", "the change beyond float precision (1e-9 of the values' scale)",
            f"change {v - c:.6g}", abs(v - c) > tol,
        ),
    )  # fmt: skip
    kw = {"value": v, "start": a, "end": b, "interval_steps": hold}
    if any(x.met is False for x in conds):
        return ExactLevel(c, n_ref, "insufficient", conds, **kw)  # type: ignore[arg-type]
    idx = np.flatnonzero(seen)
    first, last = int(idx[0]), int(idx[-1])
    # S, in readings: where the run could have started (the gap too when it opens the window)
    starts = max(1.0, (int(seen.sum()) - need_run) / hold + 1)
    if a == first:
        starts += max(0, gap_steps) / hold
    p_c = held_level_bound(starts, n_ref / hold, EXACT_MIN_RUN)
    return ExactLevel(
        c, n_ref, "changed", conds, to_end=b > last, from_start=a == first, p_cautious=p_c,
        **kw,  # type: ignore[arg-type]
    )  # fmt: skip
