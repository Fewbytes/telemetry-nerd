"""What the catalog says about a panel's y axis (spec §6.2, bead 2as.10). Pure: no I/O."""

from __future__ import annotations

import re

#: bounds claim -> (natural lower, natural upper); None = unbounded on that side
NATURAL: dict[str, tuple[float | None, float | None]] = {
    "≥0": (0.0, None),
    "[0,1]": (0.0, 1.0),
    "[0,100]": (0.0, 100.0),
    "none": (None, None),
}
_SELECTOR = re.compile(r"\s*([a-zA-Z_:][a-zA-Z0-9_:]*)\s*(\{[^{}]*\})?\s*", re.DOTALL)
_RATE = re.compile(
    r"\s*(?:rate|irate|increase)\(\s*([a-zA-Z_:][a-zA-Z0-9_:]*\s*(?:\{[^{}]*\})?)\s*\[[^\]]+\]\s*\)\s*"
)


def selector_parts(expr: str) -> tuple[str, str] | None:
    """(metric, `{matchers}` or "") when the whole expression is one plain selector."""
    m = _SELECTOR.fullmatch(expr)
    return (m.group(1), m.group(2) or "") if m else None


def counter_rate_parts(expr: str) -> tuple[str, str] | None:
    """(metric, `{matchers}` or "") when the expression is rate/irate/increase of one plain selector."""
    m = _RATE.fullmatch(expr)
    return selector_parts(m.group(1)) if m else None


def counter_rate_metric(expr: str) -> str | None:
    """The metric when the expression is rate/irate/increase of one plain selector."""
    parts = counter_rate_parts(expr)
    return parts[0] if parts else None


_NUM = r"[-+]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][-+]?\d+)?"
_INTERVAL = re.compile(rf"\[\s*({_NUM})\s*,\s*({_NUM})\s*\]")
_HALF = re.compile(rf"(≥|>=|≤|<=)\s*({_NUM})")


def parse_bounds(text: str) -> tuple[float | None, float | None] | None:
    """(lo, hi) for a bounds notation: a preset, `[lo,hi]`, `≥lo` or `≤hi`; None if not one."""
    if not isinstance(text, str):
        return None
    t = text.strip()
    if t in NATURAL:
        return NATURAL[t]
    if m := _INTERVAL.fullmatch(t):
        lo, hi = float(m.group(1)), float(m.group(2))
        return (lo, hi) if lo < hi else None
    if m := _HALF.fullmatch(t):
        v = float(m.group(2))
        return (v, None) if m.group(1) in ("≥", ">=") else (None, v)
    return None


def canonical_bounds(text: str) -> str | None:
    """The stored spelling of a bounds notation (`[100,599]`, `≥-40`), or None if invalid."""
    rng = parse_bounds(text)
    if rng is None:
        return None
    for preset, r in NATURAL.items():
        if r == rng:
            return preset
    lo, hi = rng
    if lo is not None and hi is not None:
        return f"[{lo:g},{hi:g}]"
    return f"≥{lo:g}" if lo is not None else f"≤{hi:g}"


def natural_range(bounds: str | None) -> tuple[float | None, float | None]:
    return parse_bounds(bounds or "") or (None, None)
