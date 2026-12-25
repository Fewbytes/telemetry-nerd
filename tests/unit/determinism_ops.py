"""Representative compute calls over a fixed synthetic fleet, printed as one JSON document (zek0.3,
n3sv).

`test_determinism.py` runs this module in subprocesses under different POLARS_MAX_THREADS,
PYTHONHASHSEED and source row orders (the export sorts them, as the daemon does) and asserts the documents are identical: polars group_by /
unique order (random per process), set iteration and thread partitioning must never reach output.
The calls are the compute methods the daemon makes for analyze, fleet, spectrum, filter and the
analysis panels (spc, fleet, spectrum), run as the worker runs them (`tests.unit.compute_inputs`).

    python -m tests.unit.determinism_ops [--shuffle SEED]
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
import tempfile
from pathlib import Path

import numpy as np
import polars as pl

from telemetry_nerd.model.series import BUCKET_SCHEMA, SERIES_SCHEMA, FetchResult, labels_json
from telemetry_nerd.model.series import series_id as make_series_id
from tests.unit.compute_inputs import Inputs, dataset_meta

H, DAY = 3_600_000, 86_400_000
NOW = 1_790_000_000_000 - 1_790_000_000_000 % DAY + 15 * H  # a fixed 15:00 UTC
M = 12  # members; pairs share their values so every ranking has ties to break
STEP = 300_000
RESOLUTION = 15_000


def _noise(key: str, t: np.ndarray) -> np.ndarray:
    return (
        np.array(
            [
                int.from_bytes(hashlib.blake2b(f"{key}|{x}".encode(), digest_size=4).digest())
                for x in t
            ]
        )
        / 2**32
    )


def _perm(shuffle: int | None, n: int, salt: int) -> np.ndarray:
    if shuffle is None:
        return np.arange(n)
    return np.random.default_rng([shuffle, salt]).permutation(n)


def grid(start_ms: int, end_ms: int, m: int, shuffle: int | None) -> FetchResult:
    """m series of a daily load with deterministic noise, member pairs identical; the pair (4, 5)
    is silent for an hour of every day, member 11 runs at 3x. `shuffle` permutes the rows and
    series (a source or the store owes no row order)."""
    ts = np.arange(start_ms, end_ms + 1, STEP, dtype=np.int64)
    hour = (ts % DAY) / H
    daily = 100 * (1 + 2.0 * np.exp(-(((hour - 14) / 3.5) ** 2)))
    cols: dict[str, list] = {k: [] for k in BUCKET_SCHEMA.names()}
    labels = [{"pod": f"api-{k:02d}", "job": "api"} for k in range(m)]
    for k, lb in enumerate(labels):
        y = daily * (1 + 0.1 * (_noise(f"pair{k // 2}", ts) - 0.5)) * (3 if k == 11 else 1)
        keep = ~(((ts % DAY) >= 10 * H) & ((ts % DAY) < 11 * H)) if k in (4, 5) else ts >= 0
        n = int(keep.sum())
        cols["ts_ms"] += ts[keep].tolist()
        cols["series_id"] += [make_series_id("default", lb)] * n
        cols["avg"] += y[keep].tolist()
        cols["min"] += (y[keep] * 0.9).tolist()
        cols["max"] += (y[keep] * 1.1).tolist()
        cols["count"] += [STEP // RESOLUTION] * n
    buckets = pl.DataFrame(cols, schema=BUCKET_SCHEMA)
    buckets = buckets[_perm(shuffle, buckets.height, start_ms // STEP)]
    series = pl.DataFrame(
        {
            "series_id": [make_series_id("default", lb) for lb in labels],
            "labels": [labels_json(lb) for lb in labels],
        },
        schema=SERIES_SCHEMA,
    )
    return FetchResult(buckets, series[_perm(shuffle, m, start_ms // STEP + 1)])


def ops(shuffle: int | None, tmp: Path) -> dict:
    inputs = Inputs(tmp)
    start, end = NOW - 6 * H, NOW
    expr = "sum by (pod, job) (rate(http_requests_total[5m]))"
    d = inputs.put(dataset_meta("d1", expr, start, end, STEP), grid(start, end, M, shuffle))
    few_expr = 'rate(http_requests_total{job="web"}[5m])'
    few = inputs.put(dataset_meta("d2", few_expr, start, end, STEP), grid(start, end, 3, shuffle))
    out: dict = {}

    def call(name: str, method: str, args: dict) -> None:
        try:  # a refusal is output too: its text must be as stable
            out[name] = inputs.call(method, args, now_ms=NOW)
        except ValueError as e:
            out[name] = str(e)

    call("analyze", "diagnostics.summary", {"dataset": d})
    call("fleet", "fleet.summary", {"dataset": d})
    call("spectrum", "spectrum.summary", {"dataset": d})
    call("analyze_few", "diagnostics.summary", {"dataset": few})
    call("spectrum_few", "spectrum.summary", {"dataset": few})
    for mark, layer in (
        ("fleet", {"mark": "fleet", "data": d, "fleet": {}}),
        ("spc", {"mark": "spc", "data": d}),
        ("spectrum", {"mark": "spectrum", "data": d}),
        ("spc_few", {"mark": "spc", "data": few}),
        ("spectrum_few", {"mark": "spectrum", "data": few}),
    ):
        ds = layer["data"]
        call(f"panel_{mark}", "panel.analysis", {"dataset": ds, "layer": layer, "width_px": 300})
    call("filter", "signal.filter", {
        "dataset": d, "kind": "lowpass", "period_ms": H, "reason": "smooth the daily load",
    })  # fmt: skip
    return out


def main(argv: list[str] | None = None) -> None:
    p = argparse.ArgumentParser()
    p.add_argument("--shuffle", type=int, default=None)
    args = p.parse_args(argv)
    with tempfile.TemporaryDirectory() as tmp:
        doc = ops(args.shuffle, Path(tmp))
    json.dump(doc, sys.stdout, default=str, allow_nan=True)


if __name__ == "__main__":
    main()
