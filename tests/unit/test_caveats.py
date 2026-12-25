import polars as pl

from telemetry_nerd.model.bucket_state import STATE_SCHEMA, State
from telemetry_nerd.model.caveats import Caveat, runs

STEP = 60_000


def table(rows):
    cols = list(zip(*rows))
    return pl.DataFrame(dict(zip(STATE_SCHEMA.names(), cols)), schema=STATE_SCHEMA)


def row(t, sid, s, obs=4.0):
    return (t * STEP, sid, obs, 4.0, int(s), 0)


def test_runs_merge_contiguous_buckets_into_time_spans():
    assert runs([2 * STEP, 3 * STEP, 5 * STEP], STEP) == [(STEP, 3 * STEP), (4 * STEP, 5 * STEP)]


def test_caveat_round_trips_through_json():
    c = Caveat(code="x", message="m", source="validator")
    assert Caveat.model_validate_json(c.model_dump_json()) == c


# --- interval visibility (bead 6nm) ---

RES = 15_000


def _rows(sid, counts, expected, flags=0):
    return [
        (t * STEP, sid, float(c), float(expected), int(State.OK if c else State.EMPTY), flags)
        for t, c in enumerate(counts, start=1)
    ]
