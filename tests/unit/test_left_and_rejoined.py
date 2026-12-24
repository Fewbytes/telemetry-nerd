"""left_and_rejoined (bead ojo): a silence bounded by samples on both sides and longer than the
lookback delta and REJOIN_INTERVALS series intervals is a positively observed disconnect (the
series left the source's series set and came back). Shorter silence is ordinary loss; silence at
an edge (joined late, no samples since T) is lifecycle and never reads as left (principle 9)."""

import polars as pl

from telemetry_nerd.core.coverage_check import claim_coverage
from telemetry_nerd.model.bucket_state import (
    LONG_GAP_MS,
    REJOIN_INTERVALS,
    STATE_SCHEMA,
    Flag,
    State,
    coarsen,
    compute,
    merge,
)
from telemetry_nerd.model.caveats import from_bucket_state
from telemetry_nerd.model.series import BUCKET_SCHEMA

STEP, RES = 60_000, 15_000  # 4 samples per bucket
N = 30
REJ = int(Flag.LEFT_AND_REJOINED)


def buckets(rows):
    """rows: (ts_ms, series_id, count)"""
    return pl.DataFrame(
        {
            "ts_ms": [r[0] for r in rows],
            "series_id": [r[1] for r in rows],
            "avg": [1.0 for _ in rows],
            "min": [1.0 for _ in rows],
            "max": [1.0 for _ in rows],
            "count": [r[2] for r in rows],
        },
        schema=BUCKET_SCHEMA,
    )


def series(missing, sid="a", n=N, count=4, every=1):
    """Buckets 1..n of `sid` with `count` samples every `every`-th bucket, except `missing`."""
    return [(t * STEP, sid, count) for t in range(1, n + 1) if t not in missing and t % every == 0]


def run(rows, sids=("a",), mode="samples", failed=(), n=N):
    return compute(buckets(rows), sids, start_ms=STEP, end_ms=n * STEP, step_ms=STEP,
                   resolution_ms=RES, mode=mode, failed=failed)  # fmt: skip


def col(table, name, sid="a"):
    return [v for v, s in zip(table[name].to_list(), table["series_id"].to_list()) if s == sid]


def rejoined(table, sid="a"):
    """Bucket indexes (1-based) flagged LEFT_AND_REJOINED."""
    return [i + 1 for i, f in enumerate(col(table, "flags", sid)) if f & REJ]


def test_threshold_is_the_lookback_delta_at_least():
    assert LONG_GAP_MS == 300_000 and REJOIN_INTERVALS == 5


def test_long_mid_window_gap_bounded_by_samples_is_left_and_rejoined():
    out = run(series(range(10, 17)))  # 7 min without samples, samples on both sides
    assert col(out, "state")[9:16] == [State.EMPTY] * 7
    assert rejoined(out) == list(range(10, 17))


def test_gap_of_exactly_the_lookback_delta_counts():
    assert rejoined(run(series(range(10, 15)))) == list(range(10, 15))  # 5 buckets = 5 min


def test_short_gap_is_ordinary_loss():
    out = run(series(range(10, 14)))  # 4 min < 5 min
    assert col(out, "state")[9:13] == [State.EMPTY] * 4
    assert rejoined(out) == []


def test_leading_gap_is_joined_late_not_rejoined():
    out = run(series(range(1, 12)))
    assert col(out, "state")[:11] == [State.ABSENT] * 11
    assert rejoined(out) == []


def test_trailing_gap_is_no_samples_since_not_left():
    out = run(series(range(15, N + 1)))
    assert col(out, "state")[14:] == [State.EMPTY] * 16
    assert rejoined(out) == []  # principle 9: trailing silence never reads as left


def test_unknown_inside_the_gap_is_not_a_known_disconnect():
    failed = [(13 * STEP, 13 * STEP, "timeout")]
    out = run(series(range(10, 20)), failed=failed)
    assert col(out, "state")[12] == State.UNKNOWN
    assert rejoined(out) == []  # what happened in the failed bucket is not known


def test_slow_series_needs_several_of_its_own_intervals():
    # one sample every 5 min: one lost sample leaves 9 min of silence (the lookback delta, but
    # under 5 intervals), a 30 min silence is a disconnect
    one_lost = series({15}, count=1, every=5, n=60)
    assert rejoined(run(one_lost, n=60), "a") == []
    long = series(set(range(15, 46)), count=1, every=5, n=60)
    out = run(long, n=60)
    assert rejoined(out)
    assert all(s == State.EMPTY for s, f in zip(col(out, "state"), col(out, "flags")) if f & REJ)


def test_presence_mode_judges_points_per_bucket():
    assert rejoined(run(series(range(10, 16)), mode="presence")) == list(range(10, 16))
    assert rejoined(run(series(range(10, 13)), mode="presence")) == []


def test_flag_survives_coarsen_and_merge():
    out = run(series(range(10, 17)) + series(set(), sid="b"), sids=("a", "b"))
    coarse = coarsen(out, 5 * STEP)
    assert any(f & REJ for f in col(coarse, "flags"))
    group = merge(out, {"a": "g", "b": "g"})
    assert any(f & REJ for f in group["flags"].to_list())


# --- panel caveat ----------------------------------------------------------------------------


def test_panel_caveat_names_series_and_span():
    out = run(series(range(10, 17)) + series(set(), sid="b"), sids=("a", "b"))
    cs = [
        c
        for c in from_bucket_state(out, {"a": "A", "b": "B"}, STEP)
        if c.code == "left_and_rejoined"
    ]
    [c] = cs
    assert c.severity == "warn" and c.source == "bucket_state"
    assert c.where.series == ["a"] and c.where.spans == [(9 * STEP, 16 * STEP)]
    assert c.message.startswith(
        "A left and rejoined: no samples for 7m (1970-01-01T00:09:00+00:00–1970-01-01T00:16:00+00:00); samples on both sides"
    )


def test_no_panel_caveat_for_short_or_edge_gaps():
    for missing in (range(10, 13), range(1, 12), range(15, N + 1)):
        out = run(series(missing))
        assert not [
            c for c in from_bucket_state(out, {"a": "A"}, STEP) if c.code == "left_and_rejoined"
        ]


# --- claim check -----------------------------------------------------------------------------

PODS = [f"p{i:02d}" for i in range(20)]
LABELS = {p: {"job": "api", "pod": p} for p in PODS}


def fleet_states(gap_pod=None, missing=()):
    rows = [r for p in PODS for r in series(missing if p == gap_pod else set(), sid=p)]
    return run(rows, sids=PODS)


def check(states, selector, window=(0, N * STEP)):
    return claim_coverage(states, *window, STEP, labels=LABELS, selector=selector, metric="up")


def test_claim_on_one_series_names_the_rejoin():
    [c] = check(fleet_states("p05", range(9, 15)), 'up{pod="p05"}')
    assert (c.code, c.severity) == ("missing_data", "warn")
    assert (
        "left and rejoined: no samples for 6m (1970-01-01T00:08:00+00:00–1970-01-01T00:14:00+00:00)"
        in c.message
    )
    assert "not distinguished" not in c.message


def test_claim_on_a_fleet_warns_left_and_rejoined_with_location():
    out = {c.code: c for c in check(fleet_states("p05", range(9, 15)), "up")}
    c = out["left_and_rejoined"]
    assert c.severity == "warn" and c.where.series == ["p05"]
    assert '{pod="p05"}' in c.message and "00:08:00" in c.message
    assert "missing_data" in out  # it still counts as missing


def test_claim_short_gap_is_loss_not_rejoin():
    out = check(fleet_states("p05", range(9, 12)), "up")
    assert "left_and_rejoined" not in {c.code for c in out}
    assert not any("rejoined" in c.message for c in out)


def test_claim_trailing_silence_is_membership_not_rejoin():
    out = {c.code: c for c in check(fleet_states("p05", range(20, N + 1)), "up")}
    assert "left_and_rejoined" not in out
    assert "no samples since" in out["membership"].message
    assert "rejoined" not in out["membership"].message


def test_claim_reads_the_flag_not_the_run_length():
    # a long EMPTY run without the flag (e.g. an UNKNOWN bucket split it upstream) is loss
    n = 30
    st = [State.OK] * 8 + [State.EMPTY] * 10 + [State.OK] * 12
    t = pl.DataFrame({"ts_ms": [(i + 1) * STEP for i in range(n)], "series_id": ["a"] * n,
                  "observed": [4.0 if s == State.OK else 0.0 for s in st], "expected": [4.0] * n,
                  "state": [int(s) for s in st], "flags": [0] * n}, schema=STATE_SCHEMA)  # fmt: skip
    [c] = claim_coverage(t, 0, n * STEP, STEP)
    assert "rejoined" not in c.message
