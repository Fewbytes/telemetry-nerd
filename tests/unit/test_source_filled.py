"""bucket_state honesty: unobservable expression counts (1h9.15) and the post-gap increase
spike of previous-sample backends (1h9.13)."""

import polars as pl

from telemetry_nerd.core.coverage_check import claim_coverage
from telemetry_nerd.core.summary import summarize
from telemetry_nerd.datasets.store import DatasetMeta
from telemetry_nerd.model.bucket_state import Flag, State, coarsen
from telemetry_nerd.model.caveats import UNOBSERVABLE_MESSAGE, from_bucket_state
from telemetry_nerd.model.companions import derive_states, post_gap_buckets, previous_sample_windows
from telemetry_nerd.model.series import BUCKET_SCHEMA, SERIES_SCHEMA, FetchResult
from telemetry_nerd.sources.semantics import semantics_for
from tests.unit.fakes import FakeSource, make_service

STEP = 60_000
HOLE = {3, 4, 5}  # buckets without samples (an outage)
VM = {"post_gap_increase_spike": True}


def meta(expr, flags=None):
    return DatasetMeta(
        id="d1", source="s", expr=expr, start_ms=STEP, end_ms=8 * STEP, step_ms=STEP,
        resolution_ms=15_000, semantics_flags=flags or {},
    )  # fmt: skip


def result(hole=HOLE):
    ts = [k * STEP for k in range(1, 9) if k not in hole]
    buckets = pl.DataFrame(
        {"ts_ms": ts, "series_id": ["a"] * len(ts), "avg": [15.0] * len(ts),
         "min": [15.0] * len(ts), "max": [15.0] * len(ts), "count": [4] * len(ts)},
        schema=BUCKET_SCHEMA,
    )  # fmt: skip
    series = pl.DataFrame({"series_id": ["a"], "labels": ['{"n":"a"}']}, schema=SERIES_SCHEMA)
    return FetchResult(buckets, series)


def states_of(m, r):
    return derive_states(m, r)["state"].to_list()


def flags_of(m, r):
    return derive_states(m, r)["flags"].to_list()


# --- 1h9.15 -----------------------------------------------------------------------------------


def test_unobservable_expression_is_all_unknown_and_source_filled():
    for expr in ("x / on(a) y", "x offset 5m"):
        m, r = meta(expr), result(hole=())
        assert set(states_of(m, r)) == {int(State.UNKNOWN)}, expr
        assert set(flags_of(m, r)) == {int(Flag.SOURCE_FILLED)}, expr
    # in presence mode too
    m = DatasetMeta(**{**meta("x / on(a) y").__dict__, "representation": "quantile"})
    assert set(states_of(m, result())) == {int(State.UNKNOWN)}


def test_observable_expressions_keep_count_based_states():
    for expr in ("rate(x[5m])", "sum(rate(a[5m])) / sum(rate(b[5m]))"):
        m = meta(expr)
        assert states_of(m, result()) == [0, 0, 2, 2, 2, 0, 0, 0], expr
        assert set(flags_of(m, result())) == {0}, expr


def test_unobservable_expression_is_one_dataset_level_reason_in_caveats_summary_and_claims():
    m, r = meta("x / on(a) y"), result(hole=())
    states = derive_states(m, r)
    [c] = from_bucket_state(states, {"a": "a"}, STEP)
    assert (c.code, c.message) == ("untrusted_data", UNOBSERVABLE_MESSAGE)
    assert "subquery fills gaps" in c.message
    assert c.where.series is None  # every series: no per-series list
    out = summarize(m, r, now_ms=10**12, settle_ms=0, states=states)
    assert len(out["unknown_spans"]) == 1
    assert "untrusted_data" in out["caveats"]
    assert "unobservable_counts" in out["caveats"]
    assert out["series"][0]["coverage"] == {"pct": None, "missing": None, "longest_gap": None}
    # claims are blocked and say how to rephrase
    [c] = claim_coverage(states, STEP, 8 * STEP, STEP)
    assert (c.code, c.severity) == ("untrusted_data", "blocks_claim")
    assert "subquery fills gaps" in c.message
    assert "instead of retrying" in c.message


# --- 1h9.13 -----------------------------------------------------------------------------------


def test_vm_post_gap_bucket_is_flagged_but_keeps_its_state():
    m = meta("increase(x[1m])", VM)
    assert states_of(m, result()) == [0, 0, 2, 2, 2, 0, 0, 0]
    assert flags_of(m, result()) == [0, 0, 0, 0, 0, int(Flag.POST_GAP), 0, 0]
    # after an unknown (failed) span too
    m = DatasetMeta(**{**m.__dict__, "failed_spans": [[3 * STEP, 4 * STEP, "boom"]]})
    assert flags_of(m, result(hole=(3, 4)))[4] == int(Flag.POST_GAP)


def test_post_gap_spike_is_located_on_the_bucket_in_caveats_claims_and_summary():
    m, r = meta("delta(x[1m])", VM), result()
    states = derive_states(m, r)
    codes = {c.code: c for c in from_bucket_state(states, {"a": "{n}"}, STEP)}
    spike = codes["post_gap_spike"]
    assert spike.severity == "warn"
    assert spike.where.spans == [(5 * STEP, 6 * STEP)]
    assert spike.where.series == ["a"]
    assert "not a real spike" in spike.message
    [c] = [c for c in claim_coverage(states, STEP, 8 * STEP, STEP) if c.code == "post_gap_spike"]
    assert c.severity == "warn"
    assert c.where.spans == [(5 * STEP, 6 * STEP)]
    assert not [
        c for c in claim_coverage(states, 6 * STEP, 8 * STEP, STEP) if c.code == "post_gap_spike"
    ]
    out = summarize(m, r, now_ms=10**12, settle_ms=0, states=states)
    assert "post_gap_spike" in out["caveats"]


def test_no_post_gap_flag_without_a_previous_sample_spike():
    cases = [
        ("increase(x[1m])", {}, HOLE),  # prometheus semantics never flag
        ("increase(x[1m])", VM, ()),  # no gap
        ("increase(x[1m])", VM, {1, 2, 3}),  # a series start is not a gap
        ("max_over_time(x[1m])", VM, HOLE),  # other expressions
        ("rate(x[3m])", VM, HOLE),  # the rate family: VM leaves that bucket empty
    ]
    for expr, flags, hole in cases:
        assert set(flags_of(meta(expr, flags), result(hole=hole))) == {0}, expr


def test_previous_sample_functions():
    cases = [
        ("sum by (a) (delta(x[1m]))", True),
        ("idelta(x[1m])", True),
        ("increase_pure(x[1m])", True),
        # VM leaves the first bucket after a gap empty for these: nothing to flag (vm__pg_*)
        ("rate(x[1m])", False),
        ('up{job="rate("}', False),
    ]
    for expr, hit in cases:
        assert bool(previous_sample_windows(expr)) is hit, expr


def test_post_gap_bucket_count_follows_the_range():
    cases = [
        ("sum(delta(x[150s]))", 3),
        ("increase(x[1h30m])", 90),  # compound duration
        ("increase(x[$__range])", 1),  # unparsable range: first bucket only
        ("IDelta(x[5m])", 1),  # raw sample, first bucket only whatever the window
        ("rate(x[5m])", 0),
        # a subquery over the call keeps the spike inside its window: reaches add up
        ("rate(increase(x[5m])[10m:1m])", 15),
        ("increase(rate(x[1m])[5m:30s])", 5),  # outermost range of the call, not the inner one
        ("sum(increase(x[2m])) / sum(increase(y[3m]))", 3),
    ]
    for expr, n in cases:
        assert post_gap_buckets(expr, STEP) == n, expr


def test_post_gap_flags_follow_the_window():
    post = int(Flag.POST_GAP)
    # idelta flags only the first bucket even on a wide window
    assert flags_of(meta("idelta(x[3m])", VM), result(hole={2})) == [0, 0, post, 0, 0, 0, 0, 0]
    # a wide window flags every bucket that reaches over the gap, up to the next gap
    m = meta("increase(x[3m])", VM)
    assert flags_of(m, result(hole={3, 4, 6})) == [0, 0, 0, 0, post, 0, post, post]
    assert flags_of(m, result(hole={2})) == [0, 0, post, post, post, 0, 0, 0]


def test_coarsened_post_gap_with_failed_span_keeps_the_failure_reason():
    base = meta("increase(x[1m])", VM)
    failed = [(4 * STEP, 4 * STEP, "boom")]
    m = DatasetMeta(**{**base.__dict__, "failed_spans": [list(f) for f in failed]})
    # bucket 4 failed, bucket 5 is post-gap; both coarsen into the bucket ending at 6
    states = coarsen(derive_states(m, result(hole={4})), 3 * STEP)
    caveats = from_bucket_state(states, {"a": "a"}, 3 * STEP, failed)
    [untrusted] = [c for c in caveats if c.code == "untrusted_data"]
    assert "boom" in untrusted.message and "cannot be observed" not in untrusted.message
    # that coarse bucket is UNKNOWN: no spike claim for it
    assert "post_gap_spike" not in {c.code for c in caveats}
    # a post-gap bucket in a coarse bucket that is not UNKNOWN still gets its caveat
    states = coarsen(derive_states(meta("increase(x[1m])", VM), result(hole={3, 4, 5})), 3 * STEP)
    assert "post_gap_spike" in {c.code for c in from_bucket_state(states, {"a": "a"}, 3 * STEP)}


def test_failed_span_on_an_unobservable_expression_names_both():
    base = meta("x / on(a) y")
    m = DatasetMeta(**{**base.__dict__, "failed_spans": [[3 * STEP, 4 * STEP, "boom"]]})
    r = result(hole=())
    [c] = from_bucket_state(derive_states(m, r), {"a": "a"}, STEP, [(3 * STEP, 4 * STEP, "boom")])
    assert "cannot be observed" in c.message and "boom" in c.message


class _Sourced(FakeSource):
    def __init__(self, backend):
        super().__init__()
        self.semantics = semantics_for(backend)


async def test_query_records_semantics_hint_in_dataset_meta(tmp_path):
    svc = make_service(tmp_path, _Sourced("victoriametrics"))
    ds = (await svc.query("rate(x[1m])", start="now-2h", end="now-1h", step="1m"))["dataset"]
    assert svc.datasets.meta(ds).semantics_flags == VM


def test_old_stored_meta_without_the_field_still_loads():
    old = {k: v for k, v in meta("up").to_dict().items() if k != "semantics_flags"}
    assert DatasetMeta(**old).semantics_flags == {}
