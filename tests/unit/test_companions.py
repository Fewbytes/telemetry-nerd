from typing import get_args

import polars as pl

from telemetry_nerd.analysis.filters import Kind as FilterKind
from telemetry_nerd.devtools.synthetic import periodic_buckets
from telemetry_nerd.model.companions import KINDS, OPS, SOURCE_AGGREGATED, policy
from telemetry_nerd.model.time import TimeRange

DATASET_OPS = {"query", "query_distribution", "lod", "dist_rebucket", *get_args(FilterKind)}


def test_every_op_declares_every_companion_kind_and_an_undeclared_op_drops():
    for op in DATASET_OPS:
        for kind in KINDS:
            assert kind in OPS.get(op, {}), f"op {op!r} does not declare companion {kind!r}"
    assert policy("some_future_op", "bucket_state") == "drop"


def test_source_aggregation_detection():
    cases = [
        ("sum by (job) (rate(x[5m]))", True),
        ("histogram_quantile(0.9, sum by (le) (rate(x[5m])))", True),
        ('label_replace(sum(x), "a", "b", "c", "d")', True),
        ("rate(x[5m])", False),
        ("count_over_time(x[5m])", False),
    ]
    for expr, agg in cases:
        assert bool(SOURCE_AGGREGATED.search(expr)) is agg, expr


M, DAY = 60_000, 86_400_000
SPAN = DAY  # long enough for a 1h lowpass; the daily cycle is not what is tested


def _filtered(svc):
    r = periodic_buckets(0, SPAN, M, [(5 * M, 3, None), (DAY, 5, None)], noise=1, seed=1)
    d = svc.datasets.put(
        source="default", expr="queue_depth", rng=TimeRange(0, SPAN), step_ms=M,
        resolution_ms=15_000, result=r, representation="bucket_agg",
    ).id  # fmt: skip
    return d, svc.filter(d, "lowpass", "1h", "trend")["dataset"]


def _tiles(counts: list[int], fill: float) -> tuple:
    """One series, 15 s buckets from 0: `counts` samples per bucket; a bucket without samples
    carries the source's value `fill` with count 0 (as PromQLSource.fetch returns it)."""

    from telemetry_nerd.model.series import BUCKET_SCHEMA, SERIES_SCHEMA, FetchResult

    rows = [
        {"ts_ms": i * 15_000, "series_id": "a", "avg": fill if c == 0 else 150.0 * c,
         "min": fill if c == 0 else 150.0 * c, "max": fill if c == 0 else 150.0 * c, "count": c}
        for i, c in enumerate(counts)
    ]  # fmt: skip
    series = pl.DataFrame({"series_id": ["a"], "labels": ['{"i":"a"}']}, schema=SERIES_SCHEMA)
    return FetchResult(pl.from_dicts(rows, schema=BUCKET_SCHEMA), series), len(counts)


# scrapes on the tile edges: 1 in 4 lands just past its edge (a 0 tile, then a 2 one); then a
# 3 min outage (12 tiles), then steady again
_SPILLED = [1, 1, 1, 0, 2, 1, 1, 0, 2, 1] * 4 + [0] * 12 + [1] * 20


# a job scraped every 60 s, read at a 15 s step: bucket_state reads its 0 buckets OK (cadence held)
_SLOW = [1, 0, 0, 0] * 8
