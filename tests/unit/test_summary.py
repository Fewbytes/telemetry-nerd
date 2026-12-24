import json
from dataclasses import replace

import polars as pl

from telemetry_nerd.core.summary import summarize
from telemetry_nerd.datasets.store import DatasetMeta
from telemetry_nerd.model.series import BUCKET_SCHEMA, SERIES_SCHEMA, FetchResult, labels_json

NOW = 10_000_000
STEP = 1000


def meta(start=0, end=4000, step=STEP, resolution=STEP):
    return DatasetMeta(
        id="d1", source="s", expr="up", start_ms=start, end_ms=end,
        step_ms=step, resolution_ms=resolution,
    )  # fmt: skip


def result(rows, names):
    """rows: (ts, series_id, avg, min, max, count)"""
    cols = list(zip(*rows, strict=True)) if rows else [[]] * 6
    buckets = pl.DataFrame(
        dict(zip(BUCKET_SCHEMA.names(), cols, strict=True)), schema=BUCKET_SCHEMA
    )
    series = pl.DataFrame(
        {"series_id": list(names), "labels": [labels_json({"n": n}) for n in names.values()]},
        schema=SERIES_SCHEMA,
    )
    return FetchResult(buckets, series)


def run(m, r, **kw):
    return summarize(m, r, now_ms=NOW, settle_ms=300_000, **kw)


def test_basic_caveats_empty_gaps_clean_partial_and_settling():
    out = run(meta(), result([], {}))
    assert out["series_count"] == 0
    assert out["series"] == []
    assert "empty" in out["caveats"]
    rows = [(t, "a", 1.0, 1.0, 1.0, 1) for t in (0, 1000, 2000, 3000, 4000)]
    # b: missing 1000 and 3000; count==0 and no value at 2000
    rows += [
        (0, "b", 1.0, 1.0, 1.0, 1),
        (2000, "b", None, None, None, 0),
        (4000, "b", 1.0, 1.0, 1.0, 1),
    ]
    # c: count==0 with a value at 2000: a spilled scrape's bucket kept with the expression's own
    # value (companions.settle_unobserved, uup) is data, not a gap
    rows += [(t, "c", 1.0, 1.0, 1.0, 0 if t == 2000 else 1) for t in (0, 1000, 2000, 3000, 4000)]
    out = run(meta(), result(rows, {"a": "a", "b": "b", "c": "c"}))
    gaps = {s["labels"]["n"]: s["gaps"] for s in out["series"]}
    assert gaps == {"a": 0, "b": 3, "c": 0}
    assert out["caveats"][0] == "gaps"
    rows = [(t, "a", 1.0, 1.0, 1.0, 1) for t in (0, 1000, 2000, 3000, 4000)]
    assert "gaps" not in run(meta(), result(rows, {"a": "a"}))["caveats"]
    rows = [(0, "a", 1.0, 1.0, 1.0, 1)]
    assert run(meta(end=0), result(rows, {"a": "a"}))["caveats"] == []
    m = DatasetMeta(**{**meta(end=0).to_dict(), "partial": 2})
    out = run(m, result([(0, "a", 1.0, 1.0, 1.0, 1)], {"a": "a"}))
    assert "partial" in out["caveats"]
    rows = [(0, "a", 1.0, 1.0, 1.0, 1)]
    m = meta(end=0, step=1000, resolution=60_000)
    m = DatasetMeta(**{**m.to_dict(), "start_ms": NOW - 1000, "end_ms": NOW - 1000})
    out = run(m, result([(NOW - 1000, "a", 1.0, 1.0, 1.0, 1)], {"a": "a"}))
    assert {"fake_resolution", "settling"} <= set(out["caveats"])
    del rows


def test_means_top_series_and_non_finite_or_valueless_buckets():
    rows = [(0, "a", 1.0, 1.0, 1.0, 1), (1000, "a", 4.0, 4.0, 4.0, 3)]
    out = run(meta(end=1000), result(rows, {"a": "a"}))
    assert out["series"][0]["mean"] == 3.25  # (1*1 + 4*3) / 4, not (1+4)/2
    rows = [(0, "a", 0.0, 0.0, 0.0, 0)]
    out = run(meta(end=0), result(rows, {"a": "a"}))
    assert out["series"][0]["mean"] is None  # count-weighted: a bucket without samples weighs 0
    assert out["series"][0]["gaps"] == 0  # its value is kept data (uup), not a gap
    names = {f"s{k}": f"s{k}" for k in range(7)}
    rows = [(0, f"s{k}", 1.0, 0.0, float(k), 1) for k in range(7)]
    out = run(meta(end=0), result(rows, names), top=3)
    assert out["series_count"] == 7
    assert out["more_series"] == 4
    assert [s["max"] for s in out["series"]] == [6.0, 5.0, 4.0]
    nan = float("nan")
    rows = [
        (0, "a", 2.0, 2.0, 2.0, 1),
        (1000, "a", None, None, None, 9),  # adapter nulled a NaN bucket; count kept
        (2000, "a", nan, nan, nan, 9),  # raw NaN must be treated the same
    ]
    out = run(meta(end=2000), result(rows, {"a": "a"}))
    assert "non_finite" in out["caveats"]
    assert out["series"][0]["mean"] == 2.0  # not 2*1/19
    assert out["series"][0]["min"] == 2.0
    assert json.dumps(out, allow_nan=False)
    rows = [(0, "a", 1.0, 1.0, 1.0, 1)]
    assert "non_finite" not in run(meta(end=0), result(rows, {"a": "a"}))["caveats"]
    # 1h9.16: a series of count-only buckets has no mean/min/max (never 0), flags `no_value`
    # (absence, cause unknown), and is no gap: its samples arrived.
    rows = [(t * 1000, "a", None, None, None, 4) for t in range(3)]
    out = run(meta(end=2000), result(rows, {"a": "a"}))
    assert "no_value" in out["caveats"] and "non_finite" not in out["caveats"]
    s = out["series"][0]
    assert (s["mean"], s["min"], s["max"]) == (None, None, None)
    assert s["gaps"] == 0
    assert json.dumps(out, allow_nan=False)
    nan = float("nan")
    out = run(meta(end=0), result([(0, "a", nan, nan, nan, 4)], {"a": "a"}))
    assert "non_finite" in out["caveats"] and "no_value" not in out["caveats"]


def _quantile_inputs(counts, values, n_min=200):

    from telemetry_nerd.datasets.store import DatasetMeta
    from telemetry_nerd.model.series import BUCKET_SCHEMA, SERIES_SCHEMA, FetchResult

    ts = [1_000 + 60_000 * i for i in range(len(values))]
    buckets = pl.DataFrame(
        {
            "ts_ms": ts,
            "series_id": ["a"] * len(ts),
            "avg": values,
            "min": values,
            "max": values,
            "count": counts,
        },
        schema=BUCKET_SCHEMA,
    )
    series = pl.DataFrame({"series_id": ["a"], "labels": ['{"r":"x"}']}, schema=SERIES_SCHEMA)
    meta = DatasetMeta(
        id="d1",
        source="s",
        expr="histogram_quantile(0.95, x)",
        start_ms=ts[0],
        end_ms=ts[-1],
        step_ms=60_000,
        resolution_ms=15_000,
        representation="quantile",
        quantile=0.95,
        n_min=n_min,
    )
    return meta, FetchResult(buckets, series)


def test_quantile_summary_reports_n_and_never_averages_or_says_n_is_unknown():
    meta, result = _quantile_inputs([10, 300, 500, 12], [34.0, 0.6, 0.7, 0.2])
    s = summarize(meta, result, now_ms=10**13, settle_ms=0)
    [row] = s["series"]
    assert s["quantile"] == 0.95 and s["n_min"] == 200
    assert row["mean"] is None
    assert row["n_total"] == 822
    assert (row["meaningful_buckets"], row["buckets"]) == (2, 4)
    assert (row["min"], row["max"]) == (0.6, 0.7)  # the n=10 spike is not a meaningful p95
    assert "low_count" in s["caveats"]
    meta, result = _quantile_inputs([1, 1], [0.3, 0.4], n_min=None)
    s = summarize(meta, result, now_ms=10**13, settle_ms=0)
    assert "n_unknown" in s["caveats"]
    assert (s["series"][0]["min"], s["series"][0]["max"]) == (0.3, 0.4)
    # the count column is a placeholder: it must not be reported as n
    assert s["series"][0]["n_total"] is None and s["series"][0]["meaningful_buckets"] is None
    meta, result = _quantile_inputs([0, 300], [0.3, 0.4])
    s = summarize(meta, result, now_ms=10**13, settle_ms=0)
    row = s["series"][0]
    assert (row["buckets"], row["meaningful_buckets"], row["gaps"]) == (2, 1, 0)
    assert "low_count" in s["caveats"] and "gaps" not in s["caveats"]


def _dist(cum_by_ts, *, start=60_000, end=180_000, step=60_000):
    from telemetry_nerd.analysis.histogram import from_matrix

    by_le: dict[str, list] = {}
    for t, cum in cum_by_ts.items():
        for le, v in cum.items():
            by_le.setdefault(le, []).append([t / 1000, str(v)])
    dist = from_matrix("s", [{"metric": {"le": le}, "values": v} for le, v in by_le.items()], "e")
    m = DatasetMeta(
        id="d1", source="s", expr="e", start_ms=start, end_ms=end, step_ms=step,
        resolution_ms=15_000, representation="distribution", n_min=20,
        scheme=dist.scheme.to_dict(), source_caveats=list(dist.caveats),
    )  # fmt: skip
    return m, dist


def test_distribution_summary_counts_columns_bounds_quantiles_and_flags_low_n():
    from telemetry_nerd.core.summary import summarize_distribution

    m, dist = _dist({60_000: {"1": 15, "+Inf": 30}, 120_000: {"1": 0, "+Inf": 0}})
    s = summarize_distribution(m, dist, now_ms=NOW, settle_ms=0)
    [row] = s["series"]
    assert s["buckets"] == "classic le buckets: 1"
    assert (row["n_total"], row["columns"], row["zero_columns"], row["missing_columns"]) == (
        30,
        2,
        1,
        1,
    )
    assert row["quantile_buckets"] == {"p50": ["-Inf", 1.0]}  # p90 needs n >= 100
    assert s["caveats"][0] == "gaps"
    assert "overflow" in s["caveats"]
    from telemetry_nerd.core.summary import summarize_distribution

    m, dist = _dist({60_000: {"1": 3, "+Inf": 5}}, end=60_000)
    s = summarize_distribution(m, dist, now_ms=NOW, settle_ms=0)
    assert s["series"][0]["low_n_columns"] == 1
    assert s["series"][0]["quantile_buckets"] == {}
    assert "low_count" in s["caveats"]


async def test_summary_reports_coverage(tmp_path):
    from tests.unit.fakes import make_service
    from tests.unit.test_service import HoleySource

    svc = make_service(tmp_path, HoleySource())
    out = await svc.query("up", start="now-2h", end="now-1h", step="1m")
    s = out["summary"]
    assert "missing_data" in s["caveats"]
    cov = {tuple(x["labels"].items()): x["coverage"] for x in s["series"]}
    worst = min(cov.values(), key=lambda c: c["pct"])
    assert worst["longest_gap"] == "3m" and worst["pct"] < 1.0
    assert s["unknown_spans"] == []


def test_missing_data_and_unknown_spans_and_their_coverage():
    rows = [(t, "a", 1.0, 1.0, 1.0, 1) for t in (0, 1000, 3000, 4000)]
    out = run(meta(), result(rows, {"a": "a"}))
    assert "missing_data" in out["caveats"] and "untrusted_data" not in out["caveats"]
    m = replace(meta(), failed_spans=[[1000, 2000, "boom"]])
    out = run(m, result(rows, {"a": "a"}))
    assert "untrusted_data" in out["caveats"] and out["unknown_spans"] == [
        ["1970-01-01T00:00:00+00:00", "1970-01-01T00:00:02+00:00", "boom"]
    ]
    m = replace(meta(), failed_spans=[[1000, 2000, "boom"]])
    out = run(m, result([], {}))
    assert out["caveats"][0] == "empty" and "untrusted_data" in out["caveats"]
    assert len(out["unknown_spans"]) == 1
    spans = [[t, t, "x"] for t in range(1000, 60_000, 2000)]  # 30 separate spans
    m = replace(meta(end=100_000), failed_spans=spans)
    out = run(m, result([], {}))
    assert len(out["unknown_spans"]) == 10 and out["unknown_spans_more"] == 20
    rows = [(t, "a", 1.0, 1.0, 1.0, 1) for t in range(0, 10_000, 1000)]
    failed = [[1000, 2000, "timeout"], [5000, 5000, "boom"], [20_000, 30_000, "outside"]]
    out = run(replace(meta(end=9000), failed_spans=failed), result(rows, {"a": "a"}))
    assert [(a[17:19], b[17:19], why) for a, b, why in out["unknown_spans"]] == [
        ("00", "02", "timeout"),
        ("04", "05", "boom"),
    ]
    rows = [(t, "a", 1.0, 1.0, 1.0, 1) for t in range(0, 4000, 1000)]
    out = run(replace(meta(end=3000), expr="a / on(job) b"), result(rows, {"a": "a"}))
    assert [why for *_ab, why in out["unknown_spans"]] == ["subquery_fills_gaps"]
    # Unknown is neither present nor missing: the other nine buckets read full coverage, no gap,
    # and the failure is reported as an unknown span.
    rows = [(t, "a", 1.0, 1.0, 1.0, 1) for t in range(0, 10_000, 1000) if t != 4000]
    out = run(
        replace(meta(end=9000), failed_spans=[[4000, 4000, "boom"]]), result(rows, {"a": "a"})
    )
    assert out["series"][0]["coverage"] == {"pct": 1.0, "missing": "0s", "longest_gap": None}
    assert len(out["unknown_spans"]) == 1 and "untrusted_data" in out["caveats"]
    rows = [(t, "a", 1.0, 1.0, 1.0, 1) for t in range(0, 4000, 1000)]
    out = run(replace(meta(end=3000), failed_spans=[[0, 3000, "boom"]]), result(rows, {"a": "a"}))
    assert out["series"][0]["coverage"]["pct"] is None


def test_series_interval_codes_jitter_and_cadence_in_summary():
    # configured 250ms, scraped once per 1s bucket: the series' own rate differs
    rows = [(i * STEP, "a", 1.0, 1.0, 1.0, 1) for i in range(5)]
    out = run(meta(resolution=250), result(rows, {"a": "a"}))
    assert "interval_differs" in out["caveats"] and "interval_change" not in out["caveats"]
    # at the configured rate: neither
    rows = [(i * STEP, "a", 1.0, 1.0, 1.0, 4) for i in range(5)]
    out = run(meta(resolution=250), result(rows, {"a": "a"}))
    assert not {"interval_differs", "interval_change"} & set(out["caveats"])
    # rate change within the window
    counts = [4, 4, 4, 4, 1, 1, 1, 1]
    rows = [(i * STEP, "a", 1.0, 1.0, 1.0, c) for i, c in enumerate(counts)]
    out = run(meta(end=7000, resolution=250), result(rows, {"a": "a"}))
    assert "interval_change" in out["caveats"]
    counts = [4, 3, 4, 4, 4, 3, 4, 4, 4]
    rows = [(i * STEP, "a", 1.0, 1.0, 1.0, c) for i, c in enumerate(counts)]
    m = meta(end=8000, resolution=250)  # expected 4 per 1s bucket
    out = run(m, result(rows, {"a": "a"}))
    assert "missing_data" not in out["caveats"] and "untrusted_data" not in out["caveats"]
    assert out["series"][0]["coverage"]["missing"] == "0s"
    rows = [(t, "a", 1.0, 1.0, 1.0, 1) for t in range(0, 61_000, 4000)]
    out = run(meta(end=60_000, resolution=1000), result(rows, {"a": "a"}))
    cov = out["series"][0]["coverage"]
    assert cov["pct"] == 1.0 and cov["missing"] == "0s"
    assert "missing_data" not in out["caveats"] and "interval_differs" in out["caveats"]
    from collections import Counter

    c = Counter(-(-t // STEP) * STEP for t in range(370, 240_000, 1100))
    rows = [(t, "a", 1.0, 1.0, 1.0, n) for t, n in sorted(c.items())]
    out = run(meta(end=240_000), result(rows, {"a": "a"}))
    assert "untrusted_data" in out["caveats"] and "missing_data" not in out["caveats"]
    assert out["unknown_spans"] and {s[2] for s in out["unknown_spans"]} == {"cadence_or_loss"}
    # the source's series interval (1.1 s, configured or learned) says which: a cadence, all OK
    known = replace(meta(end=240_000, resolution=1100),
                    semantics_flags={"series_interval_known": True})  # fmt: skip
    out = run(known, result(rows, {"a": "a"}))
    assert "untrusted_data" not in out["caveats"] and out["unknown_spans"] == []
    # an assumed default says nothing (principle 15)
    out = run(meta(end=240_000, resolution=1100), result(rows, {"a": "a"}))
    assert "untrusted_data" in out["caveats"]


def test_silent_members_and_left_and_rejoined():
    # a lost 1 bucket, b 2, c 3, d none; ranked by value (a first), the silent ones are anywhere
    lost = {"a": [4000], "b": [4000, 5000], "c": [4000, 5000, 6000], "d": []}
    rows = [
        (t, sid, 10.0 - k, 10.0 - k, 10.0 - k, 1)
        for k, sid in enumerate("abcd")
        for t in range(0, 10_000, 1000)
        if t not in lost[sid]
    ]
    out = run(meta(end=9000), result(rows, {s: s for s in "abcd"}), top=2)
    assert [(m["labels"], m["silent_for"]) for m in out["silent_members"]] == [
        ({"n": "c"}, "3s"),
        ({"n": "b"}, "2s"),
    ]
    assert out["silent_more"] == 1
    rows = [(t, "a", 1.0, 1.0, 1.0, 1) for t in range(0, 5000, 1000)]
    out = run(meta(end=4000), result(rows, {"a": "a"}))
    assert "silent_members" not in out and "silent_more" not in out
    m = meta(start=60_000, end=30 * 60_000, step=60_000, resolution=15_000)
    gap, short = range(10, 17), range(20, 22)  # 7 min bounded by samples; 2 min
    rows = [
        (t * 60_000, sid, 1.0, 1.0, 1.0, 4)
        for sid, missing in (("a", gap), ("b", short))
        for t in range(1, 31)
        if t not in missing
    ]
    out = run(m, result(rows, {"a": "a", "b": "b"}))
    assert "left_and_rejoined" in out["caveats"]
    by = {s["labels"]["n"]: s for s in out["silent_members"]}
    assert by["a"]["left_and_rejoined"] == [
        ["1970-01-01T00:09:00+00:00", "1970-01-01T00:16:00+00:00"]
    ]
    assert "left_and_rejoined" not in by["b"]  # short loss


def kind_rows(values, counts):
    return [
        (t, "a", v, v, v, c) for t, v, c in zip(range(0, 4001, 1000), values, counts, strict=True)
    ]


def test_merge_kinds_rate_increase_ratio_and_sample_mean():
    m = replace(meta(), expr="rate(x[1m])")
    r = result(kind_rows([10, 10, 30, 10, 10], [3, 3, 1, 1, 3]), {"a": "a"})
    out = run(m, r)
    assert out["merge"] == "time_mean"
    assert out["series"][0]["mean"] == 14.0
    m = replace(meta(), expr="increase(x[1s])")
    r = result(kind_rows([150, 150, 450, 150, 150], [3, 3, 1, 1, 3]), {"a": "a"})
    row = run(m, r)["series"][0]
    assert (row["total"], row["per_s"], row["mean"]) == (1050.0, 210.0, None)
    m = replace(meta(), expr="increase(x[1s])")
    rows = kind_rows([100, 100, 100, 100, 100], [1] * 5)[:4]
    out = run(m, result(rows, {"a": "a"}))
    assert "total_lower_bound" in out["caveats"]
    assert out["series"][0]["per_s"] == 100.0
    m = replace(meta(), expr="rate(a[1m]) / rate(b[1m])")
    out = run(m, result(kind_rows([1, 2, 3, 4, 5], [1] * 5), {"a": "a"}))
    assert out["series"][0]["mean"] is None
    assert out["mean_unavailable"] == "ratio"
    code = replace(meta(), expr="code:n/out", producer={"kind": "code", "node": "n"})
    assert code.merge_kind == "sample_mean"
    assert replace(meta(), expr="status:500", query_language="elasticsearch").merge_kind == (
        "sample_mean"
    )
    assert replace(meta(), expr="rate(x[1m])", representation="quantile").merge_kind == "quantile"
