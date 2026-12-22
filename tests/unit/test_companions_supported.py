"""companions._supported, vectorised (jz08), against the row loop it replaced."""

import polars as pl
from hypothesis import given, settings
from hypothesis import strategies as st

from telemetry_nerd.model.companions import _supported

STEP = 15_000


def _supported_loop(df: pl.DataFrame, wide_ms: int | None, tiles: bool, step_ms: int) -> list:
    """The pre-jz08 implementation, verbatim: the reference."""
    seen: dict[str, dict[int, int]] = {}
    for sid, ts, c in df.select("series_id", "ts_ms", "count").iter_rows():
        if c:
            seen.setdefault(sid, {})[ts] = c
    last = {sid: max(t) for sid, t in seen.items()}
    back = (wide_ms // step_ms - 1) if wide_ms is not None else 0
    out = []
    for sid, ts, c in df.select("series_id", "ts_ms", "count").iter_rows():
        if c != 0:
            out.append(True)
            continue
        s = seen.get(sid, {})
        ok = True
        if wide_ms is not None:
            ok = any(ts - k * step_ms in s for k in range(1, back + 1))
        if tiles:
            ok = ok and (ts < last.get(sid, ts) or s.get(ts - step_ms, 0) >= 2)
        out.append(ok)
    return out


# (series, slot, sub-step offset, count): slots repeat and skip, some off the lattice, some null
_row = st.tuples(
    st.sampled_from(["a", "b", "c"]),
    st.integers(0, 40),
    st.sampled_from([0, 0, 0, 0, 7_000]),
    st.one_of(st.none(), st.integers(0, 3), st.integers(0, 3)),
)


@settings(max_examples=400)
@given(
    rows=st.lists(_row, max_size=60),
    wide=st.one_of(st.none(), st.sampled_from([STEP + 1, 2 * STEP, 60_000, 5 * 60_000])),
    tiles=st.booleans(),
    sort=st.booleans(),
)
def test_supported_matches_the_row_loop(rows, wide, tiles, sort):
    df = pl.DataFrame(
        {
            "series_id": [r[0] for r in rows],
            "ts_ms": [r[1] * STEP + r[2] for r in rows],
            "count": [r[3] for r in rows],
        },
        schema={"series_id": pl.String, "ts_ms": pl.Int64, "count": pl.Int64},
    )
    if sort:  # as settle_unobserved passes it
        df = df.sort("series_id", "ts_ms")
    got = _supported(df, wide, tiles, STEP)
    assert got.dtype == pl.Boolean and len(got) == df.height
    assert got.to_list() == _supported_loop(df, wide, tiles, STEP)


def test_supported_cases():
    # a: samples at 0, 1, 4; zero rows at 2, 3, 5 (5 after the last sample); b: no sample at all
    df = pl.DataFrame(
        {
            "series_id": ["a"] * 6 + ["b"],
            "ts_ms": [t * STEP for t in (0, 1, 2, 3, 4, 5, 0)],
            "count": [1, 2, 0, 0, 1, 0, 0],
        }
    )
    # tiles: a later sample carries 2, 3; 5 has none; b none
    T, F = True, False
    assert _supported(df, None, True, STEP).to_list() == [T, T, T, T, T, F, F]
    # a 45 s window (back 2 buckets): 2 sees 1 and 0, 3 sees 1, 5 sees 4
    assert _supported(df, 45_000, False, STEP).to_list() == [True] * 6 + [False]
    # a 30 s window (back 1): 3's bucket before (2) has no sample
    assert _supported(df, 30_000, False, STEP).to_list() == [T, T, T, F, T, T, F]
