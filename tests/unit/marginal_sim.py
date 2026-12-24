"""Seeded no-change and change series for analyze's noise models off their design point
(09qv.7, 09qv.8): heavy-tailed, skewed, discrete, sample-and-hold and rounded wandering series.

`null(kind, rng, n)` draws a no-change series; `change(kind, rng, n)` one with a change in the
judged half (analyze's default baseline: the first half). `findings(d)` names the models whose
special-cause items a diagnosis holds (spc, shift, excursion, trend, variance, ...).
"""

from __future__ import annotations

import math

import numpy as np

from telemetry_nerd.analysis.diagnostics import Diagnosis, diagnose
from telemetry_nerd.analysis.sources import SPECIAL
from telemetry_nerd.analysis.spectrum import spectrum

STEP_MS = 60_000


def ar(rng: np.random.Generator, n: int, phi: float, sd: float) -> np.ndarray:
    e = rng.normal(0, sd * math.sqrt(1 - phi * phi), n)
    x = np.empty(n)
    x[0] = rng.normal(0, sd)
    for i in range(1, n):
        x[i] = phi * x[i - 1] + e[i]
    return x


def held(x: np.ndarray, k: int, rng: np.random.Generator) -> np.ndarray:
    """x read through a gauge refreshed every k steps (each reading held, a random phase)."""
    off = int(rng.integers(0, k))
    idx = np.clip((np.arange(x.size) + off) // k * k - off, 0, x.size - 1)
    return x[idx]


def null(kind: str, rng: np.random.Generator, n: int) -> np.ndarray:
    """normal | t3 | lognormal1 | poisson1 | poisson3 | round1 (rounded N(0, 1)) | holdK (an
    AR(0.5) gauge refreshed every K steps) | rarPHI_SD (rounded AR(1), sd SD of the unit, its
    mode off a cell's centre: a value wandering below the resolution)."""
    if kind == "normal":
        return rng.normal(size=n)
    if kind == "t3":
        return rng.standard_t(3, n)
    if kind == "lognormal1":
        return rng.lognormal(0, 1, n)
    if kind == "poisson1":
        return rng.poisson(1, n).astype(float)
    if kind == "poisson3":
        return rng.poisson(3, n).astype(float)
    if kind == "round1":
        return np.round(rng.normal(0, 1.0, n))
    if kind.startswith("hold"):
        return held(ar(rng, n, 0.5, 1.0), int(kind[4:]), rng)
    if kind.startswith("rar"):
        phi, sd = (float(v) for v in kind[3:].split("_"))
        return np.round(10.3 + ar(rng, n, phi, sd))
    raise ValueError(kind)


def change(kind: str, rng: np.random.Generator, n: int) -> np.ndarray:
    """stepD_NOISE (a D-sigma step at the judged half's start on normal / t3 / ar7 noise) |
    poisxR (Poisson 3 -> 3R) | lnxR (lognormal(1), median x R)."""
    judged = np.arange(n) >= n // 2
    if kind.startswith("step"):
        d, noise = kind[4:].split("_")
        base = {
            "normal": lambda: rng.normal(size=n),
            "t3": lambda: rng.standard_t(3, n),
            "ar7": lambda: ar(rng, n, 0.7, 1.0),
        }[noise]()
        return base + float(d) * judged
    if kind.startswith("poisx"):
        return rng.poisson(np.where(judged, 3 * float(kind[5:]), 3.0)).astype(float)
    if kind.startswith("lnx"):
        return rng.lognormal(np.where(judged, math.log(float(kind[3:])), 0.0), 1.0)
    raise ValueError(kind)


def run(y: np.ndarray, **kw) -> Diagnosis:
    ts = np.arange(y.size, dtype=np.int64) * STEP_MS
    try:
        sp = spectrum(ts, y, STEP_MS, top=8)
    except ValueError:
        sp = None
    return diagnose(ts, y, STEP_MS, np.arange(y.size) < y.size // 2, sp, **kw)


def findings(d: Diagnosis) -> set[str]:
    """The models behind a diagnosis' special-cause items."""
    out = set()
    for v in d.variation:
        if v["source"] != SPECIAL:
            continue
        f = v["finding"]
        if "SPC signals" in f or "out of control" in f:
            out.add("spc")
        elif f.startswith("excursion"):
            out.add("excursion")
        elif "level shift" in f or "minor shift" in f or f.startswith("exact level change"):
            out.add("shift")
        elif "trend" in f:
            out.add("trend")
        elif "variance" in f:
            out.add("variance")
        else:
            out.add("other")
    return out
