"""bucket_state: per series and bucket, how much of the expected data arrived and whether it can
be trusted (spec 2026-10-02 §5). Computed on read from bucket counts; never stored."""

from __future__ import annotations

from collections.abc import Collection, Mapping, Sequence
from enum import IntEnum, IntFlag
from typing import Literal

import polars as pl
import pyarrow as pa


class State(IntEnum):
    OK = 0
    PARTIAL = 1
    EMPTY = 2  # alive, no samples (also: silent after the last sample; spec decision 1)
    ABSENT = 3  # before the first sample in the window: not alive yet
    UNKNOWN = 4  # fetch failed / source cannot tell
    # data exists but the reading is doubtful (generic). Now: silence after a staleness marker
    # ended the series (STALE_MARKER); not gone-proven like ABSENT, not an alive miss like EMPTY
    SUSPECT = 5


class Flag(IntFlag):
    NONE = 0
    RESET = 1  # the bucket window held a counter reset (source resets(x[step]); OK/PARTIAL kept)
    INTERVAL_CHANGE = 2
    STALE_MARKER = 4
    SOURCE_FILLED = 8  # the expression's counts are subquery evaluations, not samples (UNKNOWN)
    POST_GAP = 16  # value right after a gap is computed from the sample before it (OK/PARTIAL)
    CADENCE = 32  # a skipped bucket of a cadence a little slower than the step or a loss (UNKNOWN)
    # an EMPTY bucket in a silence bounded by samples on both sides and long enough that the series
    # left the source's series set and came back (`_rejoined`); state unchanged (still missing)
    LEFT_AND_REJOINED = 64
    # data the caller supplied (plot_data, plot_csv): no source, so no series interval, lookback or
    # lifecycle; a slot is OK when the caller gave a value and EMPTY ("no value supplied") when not
    SUPPLIED = 128


PARTIAL_RATIO = 0.9
COUNT_SLACK = 0.1  # error of an estimated expected count, on top of one sample of jitter
CHANGE_RATIO = 2.0  # a series' sample rate halves or doubles within the window
CHANGE_MIN_BUCKETS = 3  # non-zero buckets each side of a rate change needs before it can be judged
CHANGE_WINDOW = 5  # non-zero buckets in the centred rate that localises a rate change
LOCAL_GAPS = 16  # non-zero-bucket gaps in each one-sided neighbourhood the cadence is judged from
LOCAL_MIN_GAPS = 2  # gaps a neighbourhood needs to stand on its own (else the other side, global)
HOLE_RATIO = 2.0  # a gap over this many times its neighbourhood's median gap is a hole, not cadence
SLOW_MIN_LONG = 2  # gaps longer than the step a neighbourhood needs before it can read as slow
SLOW_MARGIN = 1.25  # interval this far above the step: slower than the step, not a step-rate one
BASELINE_PASSES = 2  # re-estimates of the faster-than-step baseline without its short buckets
SLOW_MISS_RATIO = 1.5  # a slower-than-step series misses its cadence after this many intervals
SPILL_RATE = (0.8, 1.2)  # samples per bucket at which a scrape can spill into the next bucket
LATTICE_MIN = 4  # buckets between the skipped buckets of a cadence up to ~1.25 x the step
LATTICE_SPACINGS = 4  # consecutive regular spacings that show such a cadence around a 0 bucket
LATTICE_SLACK, LATTICE_SPREAD = 2, 0.25  # regular: spacings within max(2, 25 %) of the smallest
LATTICE_MATCH = 0.05  # a learned series interval confirms such a cadence within this much (it is
# rounded to whole seconds, which alone is 3% at 15s)
LATTICE_MATCH_CONFIGURED = 0.01  # a configured one is exact, so a periodic loss must not pass as it
# Silence this long or longer (no samples, bounded by samples or open at an edge) may be the series
# leaving and rejoining, or not existing at that time, not only lost scrapes. 5 min is Prometheus'
# default lookback delta: past it the source itself stops returning the series at an instant, so
# the series has left the set an instant query sees; shorter runs are a few lost scrapes at any
# common scrape interval (5 at 1 min). VictoriaMetrics has no fixed lookback (it derives one from
# the samples' own interval), so there it is a convention only.
LONG_GAP_MS = 300_000
# a series slower than 1 min needs as many of its own intervals: one or a few lost samples of a
# 5 min series are loss, not a disconnect
REJOIN_INTERVALS = round(LONG_GAP_MS / 60_000)

STATE_SCHEMA = pa.schema(
    [
        ("ts_ms", pa.int64()),
        ("series_id", pa.string()),
        ("observed", pa.float64()),
        ("expected", pa.float64()),
        ("state", pa.uint8()),
        ("flags", pa.uint16()),
    ]
)

Mode = Literal["samples", "presence"]
FailedSpan = tuple[int, int, str]  # inclusive bucket-ts range [a, b], reason


def grid(start_ms: int, end_ms: int, step_ms: int) -> list[int]:
    """Bucket end timestamps: multiples of step within [start, end], inclusive."""
    first = -(-start_ms // step_ms) * step_ms
    return list(range(first, end_ms + 1, step_ms))


def supplied(buckets: pa.Table, series_ids: Sequence[str], slots: Sequence[int]) -> pa.Table:
    """bucket_state of data the caller supplied, from what the caller stated alone: per series and
    slot (`slots`: the panel's grid, bucket end times), OK with observed 1 where a value was given,
    EMPTY with observed 0 where none was. Every row is flagged SUPPLIED. No source semantics apply:
    no ABSENT before a first value, no cadence, staleness or rejoin, so the series' missing count
    is exactly the slots minus its n."""
    have = {
        (sid, ts)
        for sid, ts, v in zip(
            buckets["series_id"].to_pylist(),
            buckets["ts_ms"].to_pylist(),
            buckets["avg"].to_pylist(),
            strict=True,
        )
        if v is not None
    }
    rows = [(ts, sid, 1.0 if (sid, ts) in have else 0.0) for sid in series_ids for ts in slots]
    return pa.table(
        {
            "ts_ms": [r[0] for r in rows],
            "series_id": [r[1] for r in rows],
            "observed": [r[2] for r in rows],
            "expected": [1.0] * len(rows),
            "state": [int(State.OK if r[2] else State.EMPTY) for r in rows],
            "flags": [int(Flag.SUPPLIED)] * len(rows),
        },
        schema=STATE_SCHEMA,
    )


def short(observed: pl.Expr, expected: pl.Expr) -> pl.Expr:
    """Below expected by more than jitter: one sample, or (1 - PARTIAL_RATIO) of a long bucket.
    `expected` is an estimate from the series' own spacing: COUNT_SLACK more for its error."""
    tolerance = pl.max_horizontal(pl.lit(1.0), (1 - PARTIAL_RATIO) * expected) + COUNT_SLACK
    return observed < expected - tolerance


def compute(
    buckets: pa.Table,
    series_ids: Sequence[str],
    *,
    start_ms: int,
    end_ms: int,
    step_ms: int,
    resolution_ms: int,
    mode: Mode,
    failed: Sequence[FailedSpan] = (),
    source_filled: bool = False,
    post_gap_buckets: int = 0,
    interval_known: bool = False,
    interval_by_series_ms: Mapping[str, int] | None = None,
    lattice_match: float = LATTICE_MATCH,
    stale_ended: Collection[str] = (),
    reset_cells: Collection[tuple[str, int]] = (),
    slots: Sequence[int] | None = None,
) -> pa.Table:
    """`stale_ended`: ids of series a staleness marker ended (FetchResult.stale_ended; None means
    the source cannot tell, pass ()). Their silence after the last sample reads SUSPECT +
    STALE_MARKER instead of EMPTY; silence of any other series stays EMPTY (plan decision 1).
    `source_filled`: the counts are not observed samples (expression cannot tell), so every
    bucket is UNKNOWN + SOURCE_FILLED. `resolution_ms`: the source's configured scrape interval; in
    samples mode a step at least that coarse also judges INTERVAL_CHANGE from counts (a finer step
    holds under one sample per bucket, which counts cannot show), presence mode ignores it.
    Duplicate (series_id, ts_ms) rows in `buckets` raise ValueError: a bucket is one row, and a
    join would double its state. `post_gap_buckets`: the source's increase/delta/idelta after a gap
    reaches back over the gap, so the first n OK/PARTIAL buckets after an EMPTY/UNKNOWN one
    (stopping at the next gap) are flagged POST_GAP (state unchanged); 0 turns it off.
    `interval_known`: `resolution_ms` is the source's configured or learned series interval, not
    an assumed default; only then may it confirm a cadence a little slower than the step, within
    `lattice_match` of it. `interval_by_series_ms` (series_id -> interval) replaces `resolution_ms`
    for that: a series it lacks is not confirmed (its cadence stays UNKNOWN), since the source-wide
    resolution is its coarsest job's and would pass a finer job's periodic loss as a cadence.
    `slots`: the bucket timestamps when they are no multiples of `step_ms` (calendar months);
    `reset_cells`: (series_id, ts_ms) of buckets whose window held a counter reset (the source's
    `resets(x[step])`); those buckets are flagged RESET, state unchanged."""
    if slots is not None and mode != "presence":
        raise ValueError(
            "bucket_state slots (a calendar cadence) need mode='presence': sample counts are judged per fixed step"
        )
    ts = list(slots) if slots is not None else grid(start_ms, end_ms, step_ms)
    if not ts or not series_ids:
        return STATE_SCHEMA.empty_table()
    # lazy chains, materialised (`_now`) where a frame feeds more than one branch: an eager call
    # per step is a collect each (~100 per call), one plan for all of it optimises slowly
    base = pl.LazyFrame({"series_id": list(series_ids)}, schema={"series_id": pl.String}).join(
        pl.LazyFrame({"ts_ms": ts}, schema={"ts_ms": pl.Int64}), how="cross"
    )
    rows = pl.from_arrow(buckets)
    assert isinstance(rows, pl.DataFrame)
    keys = rows.select("series_id", "ts_ms")
    dup = keys.filter(keys.is_duplicated())
    if dup.height:
        raise ValueError(
            f"bucket_state needs one row per (series_id, ts_ms); {dup.unique().height} bucket(s) "
            f"are repeated, e.g. {dup.row(0)}"
        )
    seen = (
        pl.col("count").cast(pl.Float64)
        if mode == "samples"
        else pl.col("avg").fill_nan(None).is_not_null().cast(pl.Float64)
    )
    obs = rows.lazy().select("ts_ms", "series_id", seen.alias("observed"))
    df = base.join(obs, on=["series_id", "ts_ms"], how="left").with_columns(
        pl.col("observed").fill_null(0.0)
    )
    df = _now(_mark_unknown(df, failed, source_filled))
    first = (
        df.filter(pl.col("observed") > 0)
        .group_by("series_id")
        .agg(pl.col("ts_ms").min().alias("first_seen"), pl.col("ts_ms").max().alias("last_seen"))
    )
    df = _now(df.join(first, on="series_id", how="left").sort("series_id", "ts_ms"))
    if mode == "samples":
        if not interval_known:
            confirm = None
        elif interval_by_series_ms is None:
            confirm = pl.lit(resolution_ms, dtype=pl.Int64)
        else:
            confirm = pl.col(_S).replace_strict(
                dict(interval_by_series_ms), default=None, return_dtype=pl.Int64
            )
        df = _cadence(df, step_ms, confirm, lattice_match)
    else:
        df = df.with_columns(
            pl.lit(1.0).alias("expected"),
            pl.lit(False).alias("_slow"),
            pl.lit(True).alias("_missed"),
            pl.lit(False).alias("_undet"),
        )
    unknown = pl.col("_unk") | pl.col("_undet")
    state = (
        pl.when(unknown)
        .then(int(State.UNKNOWN))
        .when(pl.col("first_seen").is_not_null() & (pl.col("ts_ms") < pl.col("first_seen")))
        .then(int(State.ABSENT))
        .when(pl.col("observed") == 0)
        .then(pl.when(pl.col("_missed")).then(int(State.EMPTY)).otherwise(int(State.OK)))
        .when(pl.col("_slow"))
        .then(int(State.OK))  # a sample on a slower-than-step series holds its cadence
        .when(short(pl.col("observed"), pl.col("expected")))
        .then(int(State.PARTIAL))
        .otherwise(int(State.OK))
    )
    df = df.with_columns(
        state.cast(pl.UInt8).alias("state"),
        pl.when(unknown).then(0.0).otherwise(pl.col("observed")).alias("observed"),
        pl.when(unknown).then(0.0).otherwise(pl.col("expected")).alias("expected"),
    )
    suspect = (
        (pl.col("state") == int(State.EMPTY))
        & pl.col("series_id").is_in(list(stale_ended))
        & (pl.col("ts_ms") > pl.col("last_seen"))
    )
    df = df.with_columns(
        pl.when(suspect).then(int(State.SUSPECT)).otherwise(pl.col("state")).alias("state")
    )
    df = _rejoined(df, step_ms, mode)
    flags = (
        pl.lit(int(Flag.SOURCE_FILLED) if source_filled else 0)
        | pl.when(pl.col("_rejoin")).then(int(Flag.LEFT_AND_REJOINED)).otherwise(0)
        | pl.when(pl.col("_undet")).then(int(Flag.CADENCE)).otherwise(0)
        | pl.when(pl.col("state") == int(State.SUSPECT)).then(int(Flag.STALE_MARKER)).otherwise(0)
    )
    if mode == "samples" and not source_filled:
        # a series with a slower-than-step stretch shows its rate in the gaps between samples (at
        # any step); the others in their counts, when the step holds several samples
        df = _now(df.with_columns(pl.col("_slow").any().over(_S).alias("_by_gap")))
        df, changed = _gap_interval_change(df)
        flags = flags | changed
        if step_ms >= resolution_ms:
            df, changed = _interval_change(_now(df))
            flags = flags | changed
    if reset_cells:
        marked = (
            pl.LazyFrame(
                {"series_id": [c[0] for c in reset_cells], "ts_ms": [c[1] for c in reset_cells]},
                schema={"series_id": pl.String, "ts_ms": pl.Int64},
            )
            .unique()
            .with_columns(pl.lit(True).alias("_reset"))
        )
        df = df.join(marked, on=["series_id", "ts_ms"], how="left").sort("series_id", "ts_ms")
        flags = flags | pl.when(pl.col("_reset").fill_null(False)).then(int(Flag.RESET)).otherwise(
            0
        )
    if post_gap_buckets > 0:  # (df is sorted by series, ts)
        is_gap = pl.col("state").is_in([int(State.EMPTY), int(State.UNKNOWN)])
        df = df.with_columns(is_gap.cum_sum().over("series_id").alias("_gap_no"))
        # position after the gap bucket that opened this run (the gap bucket itself is 0)
        pos = pl.int_range(pl.len()).over(["series_id", "_gap_no"])
        after = (
            ~is_gap
            & (pl.col("_gap_no") > 0)
            & (pl.col("state") != int(State.ABSENT))
            & (pos <= post_gap_buckets)
        )
        flags = flags | pl.when(after).then(int(Flag.POST_GAP)).otherwise(0)
    out = df.with_columns(flags.cast(pl.UInt16).alias("flags")).select(STATE_SCHEMA.names)
    return out.collect().to_arrow().cast(STATE_SCHEMA)


_S = "series_id"


def _now(lf: pl.LazyFrame) -> pl.LazyFrame:
    """Materialised: a frame that several later plans read is computed once."""
    return lf.collect().lazy()


def _merge_spans(failed: Sequence[FailedSpan]) -> list[tuple[int, int]]:
    """Failed spans as sorted, disjoint inclusive ranges."""
    out: list[tuple[int, int]] = []
    for a, b in sorted((a, b) for a, b, _reason in failed):
        if out and a <= out[-1][1]:
            out[-1] = (out[-1][0], max(out[-1][1], b))
        else:
            out.append((a, b))
    return out


def _mark_unknown(
    df: pl.LazyFrame, failed: Sequence[FailedSpan], source_filled: bool
) -> pl.LazyFrame:
    """Adds `_unk`: the bucket lies in a failed span (or the counts are source-filled). An as-of
    join onto the sorted, disjoint spans: O((rows + spans) log spans), not a chain of one
    comparison per span."""
    if not failed:
        return df.with_columns(pl.lit(source_filled).alias("_unk"))
    spans = pl.DataFrame(
        _merge_spans(failed), schema={"_a": pl.Int64, "_b": pl.Int64}, orient="row"
    ).lazy()
    inside = (pl.col("ts_ms") <= pl.col("_b")).fill_null(False)
    return (
        df.sort("ts_ms")
        .join_asof(spans, left_on="ts_ms", right_on="_a", strategy="backward")
        .with_columns((inside | source_filled).alias("_unk"))
        .drop("_a", "_b")
    )


def _rejoined(df: pl.LazyFrame, step_ms: int, mode: Mode) -> pl.LazyFrame:
    """Adds `_rejoin`: an EMPTY bucket in a silence (the 0-sample buckets between two sampled
    ones, none of them UNKNOWN) of at least max(LONG_GAP_MS, REJOIN_INTERVALS x the series
    interval). Its length is the cautious one, the 0 buckets' count x step: each bounding sample
    may sit anywhere in its bucket. A positive claim (principle 9): the series was gone from the
    source for that long and came back; why (restart with the same labels, a flapping target, a
    scrape outage) the counts cannot tell. Silence before the first sample (ABSENT) or after the
    last one is never bounded on both sides, so it is never a rejoin. The interval is the gap's
    local one (`_I`) in samples mode; in presence mode one point per bucket is all that is known,
    so the step. df is sorted by series, ts."""
    sampled = (pl.col("observed") > 0) & (pl.col("state") != int(State.UNKNOWN))
    # a segment: a sampled bucket and the silence after it, up to the next sampled bucket
    df = df.with_columns(sampled.cast(pl.Int32).cum_sum().over(_S).alias("_seg"))
    by = [_S, "_seg"]
    bounded = (pl.col("_seg") > 0) & (pl.col("_seg") < pl.col("_seg").max().over(_S))
    interval = pl.col("_I") if mode == "samples" else pl.lit(float(step_ms))
    need = pl.max_horizontal(pl.lit(float(LONG_GAP_MS)), REJOIN_INTERVALS * interval)
    long = (
        bounded
        & ~(pl.col("state") == int(State.UNKNOWN)).any().over(by)
        & ((~sampled).sum().over(by) * step_ms >= pl.when(~sampled).then(need).max().over(by))
    )
    return df.with_columns(
        (long & (pl.col("state") == int(State.EMPTY))).fill_null(False).alias("_rejoin")
    ).drop("_seg")


def _cadence(
    df: pl.LazyFrame, step_ms: int, confirm: pl.Expr | None, lattice_match: float
) -> pl.LazyFrame:
    """Adds `expected` (samples per bucket), `_slow` (bucket in a slower-than-step stretch) and
    `_missed` (a 0 bucket here is a miss). df is sorted by series, ts.

    Judged locally (spec §5.1), from the gaps between the series' non-zero buckets: the zero
    buckets between two non-zero buckets p and n, and n itself, take the interval I of the
    neighbourhood before p or the one after n, whichever is nearer the gap's own time per sample
    (so either side of a rate change reads at its own rate, and a hole at the slower one), each
    being Σgap/Σsamples over its LOCAL_GAPS gaps, holes (gaps over HOLE_RATIO x the median) left
    out. A neighbourhood is slower than the step when I > SLOW_MARGIN x step with SLOW_MIN_LONG
    gaps over the step; a gap is slower when either neighbourhood is, except in a step-rate run
    (`_step_runs`), whose gaps are not slower. Slower: a sample bucket is OK, a 0 bucket is a miss only once the time since
    the last sample (or UNKNOWN bucket) exceeds max(1.5 I, I + step), and `expected` = step / I.
    Otherwise every 0 bucket is a miss, except at about one sample per bucket a lone 0 paired with
    a 2 (a scrape that spilled into the next bucket), and `expected` is the series' samples per
    bucket over its at-or-faster-than-step gaps (holes, missed buckets' time and buckets short of
    the estimate left out; at least 1), so a series whose count drops for a stretch reads partial
    there, as before, and coverage shows the loss. A 0 bucket at a regular spacing of a cadence a little slower
    than the step is not a miss (`_lattice`).
    `interval_differs` reads the interval back as step / expected."""
    nz_b = (pl.col("observed") > 0) & ~pl.col("_unk")
    nz = _now(
        df.filter(nz_b).select(
            _S,
            "ts_ms",
            pl.col("observed").alias("_c"),
            pl.col("ts_ms").diff().over(_S).cast(pl.Float64).alias("_g"),
        )
    )
    est = _now(_local_interval(nz, "_g", step_ms))
    df = _spread(df, est, step_ms)
    alive = pl.col("first_seen").is_not_null() & (pl.col("ts_ms") >= pl.col("first_seen"))
    # an UNKNOWN bucket resets the cadence reference: what happened inside it is not known
    ref = pl.when(nz_b | pl.col("_unk")).then(pl.col("ts_ms")).forward_fill().over(_S)
    miss_after = pl.max_horizontal(SLOW_MISS_RATIO * pl.col("_I"), pl.col("_I") + step_ms)
    zero = (pl.col("observed") == 0) & ~pl.col("_unk") & alive
    rate = step_ms / pl.col("_I")
    near_one = ~pl.col("_slow") & rate.is_between(*SPILL_RATE)
    lone = nz_b.shift(1).over(_S).fill_null(False) & nz_b.shift(-1).over(_S).fill_null(True)
    df = df.with_columns(
        (zero & lone & near_one).alias("_ev0"),
        (nz_b & (pl.col("observed") >= 2) & near_one).alias("_ev2"),
        ((zero & ~lone) | pl.col("_unk")).alias("_evx"),
    )
    run0 = (pl.col("_evx") & ~pl.col("_unk")).fill_null(False)
    at = lambda e, k: e.shift(k).over(_S).fill_null(False)
    # the end of a run of exactly two 0 buckets: one lost scrape next to one that spilled. Bounded
    # by samples: next to an UNKNOWN bucket (`_evx`) the run may be longer than it shows
    evx = pl.col("_evx")
    df = df.with_columns(
        (run0 & at(run0, 1) & ~at(evx, 2) & ~at(evx, -1) & near_one).alias("_ev00")
    )
    df = _now(df)
    events = df.filter(pl.col("_ev0") | pl.col("_ev2") | pl.col("_evx")).collect()
    spilled = _spilled(events, step_ms)
    df = df.join(spilled, on=[_S, "ts_ms"], how="left", maintain_order="left")
    df = _now(
        df.with_columns(
            pl.when(pl.col("_slow"))
            .then((pl.col("ts_ms") - ref > miss_after).fill_null(True))
            .otherwise(~pl.col("_spill").fill_null(False))
            .alias("_missed")
        )
    )
    # the skipped buckets: 0s that are not a paired spill, at or slower than the step
    skipped = zero & ~pl.col("_spill").fill_null(False)
    miss = zero & pl.col("_missed") & ~pl.col("_slow")
    df = _now(_lattice(df, skipped, miss, step_ms, confirm, lattice_match))
    # at or faster than the step a missed bucket is lost time, not cadence: take it out of I
    gap_of = pl.when(nz_b).then(pl.col("ts_ms")).backward_fill().over(_S)
    lost = (
        df.filter(zero & (pl.col("_missed") | pl.col("_undet")) & ~pl.col("_slow"))
        .group_by(_S, gap_of.alias("ts_ms"))
        .agg(pl.len().alias("_lost"))
        .drop_nulls("ts_ms")
    )
    g2 = pl.col("_g") - step_ms * pl.col("_lost").fill_null(0)
    med = g2.rolling_median(window_size=2 * LOCAL_GAPS + 1, center=True, min_samples=1)
    use = g2.is_not_null() & (g2 <= HOLE_RATIO * med.over(_S)) & ~pl.col("_sl")
    # at least one sample per bucket, or 1 / SLOW_MARGIN in a series whose 0 buckets keep a
    # slightly slower cadence (its samples per bucket are below 1)
    floor = df.group_by(_S).agg(
        pl.when((pl.col("_cad") & ~pl.col("_undet")).any())
        .then(1 / SLOW_MARGIN)
        .otherwise(1.0)
        .alias("_floor")
    )
    gaps = _now(
        nz.join(lost, on=[_S, "ts_ms"], how="left", maintain_order="left")
        .join(floor, on=_S, how="left", maintain_order="left")
        .join(est.select(_S, "ts_ms", "_sl"), on=[_S, "ts_ms"], how="left", maintain_order="left")
        .with_columns(use.alias("_use"), g2.alias("_g2"))
    )

    def per_bucket(gaps: pl.LazyFrame) -> pl.LazyFrame:
        return (
            gaps.group_by(_S)
            .agg(
                pl.col("_c").filter("_use").sum().alias("_n"),
                pl.col("_g2").filter("_use").sum().alias("_t"),
                pl.col("_c").median().alias("_typ"),
                pl.col("_floor").first(),
            )
            .select(
                _S,
                pl.when(pl.col("_t") > 0)
                .then(step_ms * pl.col("_n") / pl.col("_t"))
                .otherwise(pl.col("_typ"))
                .clip(lower_bound=pl.col("_floor"))
                .alias("_fast"),
            )
        )

    # robust to sustained loss: buckets short of the estimate are left out and it is re-estimated
    # from the rest (a stretch keeping 1/4 of its samples would otherwise pull the baseline down
    # and read as most of what was expected)
    fast = per_bucket(gaps)
    for _ in range(BASELINE_PASSES):
        fast = per_bucket(
            gaps.join(fast, on=_S, how="left").with_columns(
                pl.col("_use") & ~short(pl.col("_c"), pl.col("_fast"))
            )
        )
    df = df.join(fast, on=_S, how="left", maintain_order="left")
    expected = (
        pl.when(pl.col("_slow"))
        .then(step_ms / pl.col("_I"))
        .otherwise(pl.col("_fast").fill_null(1.0))
    )
    return df.with_columns(expected.alias("expected"))


def _lattice(
    df: pl.LazyFrame,
    skipped: pl.Expr,
    miss: pl.Expr,
    step_ms: int,
    confirm: pl.Expr | None,
    lattice_match: float,
) -> pl.LazyFrame:
    """A series scraped a little slower than the step (1-1.25 x, e.g. 16.5s scrapes at a 15s step)
    skips a bucket every r / (r - 1) buckets (r = interval / step): its 0 buckets keep a regular
    spacing, at least LATTICE_MIN buckets. A step-rate series losing scrapes at random has them at
    irregular spacings (geometric), and a scrape lost in the slower series breaks the spacing
    around it. So a missed 0 bucket (`miss`: 0, not slow, not a paired spill) keeps a cadence
    (`_cad`) when its spacings to the neighbouring `skipped` 0s (not a paired spill, slow or not:
    near 1.25 x the step the local estimate flickers across SLOW_MARGIN) lie in a run of
    LATTICE_SPACINGS consecutive regular spacings, and the series' spacings are regular overall
    (their quartiles).
    Regular: the smallest at least LATTICE_MIN, the largest within max(LATTICE_SLACK,
    LATTICE_SPREAD x the smallest) of it (jitter moves a skipped bucket by one). Such a cadence
    puts two samples in a bucket only when jitter exceeds half of interval - step, which would
    also blur the spacing: a series with 2-sample buckets in more than half as many buckets as it
    has missed 0s is at the step's rate, and its 0s are losses.

    A loss recurring at a regular spacing (every n-th scrape) looks the same: counts cannot tell
    the two apart. The source's series interval can: the bucket is cadence (OK) when the interval
    the spacing implies, step x m / (m - 1) for a mean spacing of m buckets, is within
    `lattice_match` of the series' interval `confirm` (slower than the step; None when the source
    only assumed it: an assumed interval says nothing, principle 15; null for a series without
    one); otherwise it is undetermined
    (`_undet`: UNKNOWN, flagged CADENCE). Either way not `_missed`. In a series whose spacings
    are regular overall, a skipped 0 at most half the typical spacing from the next one is a loss
    (`_missed`; one of the two is), even where a neighbourhood slower than the step would hold it
    within the cadence (a lost scrape there is one more 0 in a gap: 1.5 x the interval allows
    it). Jitter moves a skipped bucket by one, not by half the spacing."""
    w = LATTICE_SPACINGS
    twos = ((pl.col("observed") >= 2) & ~pl.col("_unk")).sum().over(_S).alias("_twos")
    # a series whose own overall interval already reads at (about) the step's rate has no real
    # cadence to trust: the half-spacing pairing below still catches losses squeezed close
    # together there, even short of the quartile regularity `_steady` normally requires
    glob_ok = pl.col("_gi") <= SLOW_MARGIN * step_ms
    zeros = (
        df.with_columns(twos, miss.alias("_miss"), glob_ok.alias("_gok"))
        .filter(skipped)
        .select(
            _S,
            "ts_ms",
            "_twos",
            "_miss",
            "_gok",
            (pl.col("ts_ms").diff().over(_S) / step_ms).alias("_d"),
        )
    )
    d = pl.col("_d")
    regular = lambda lo, hi: (
        (lo >= LATTICE_MIN)
        & (hi - lo <= pl.max_horizontal(pl.lit(LATTICE_SLACK), LATTICE_SPREAD * lo))
    )
    zeros = zeros.with_columns(
        # the w spacings ending at this 0 bucket, and the series' quartiles
        regular(d.rolling_min(w).over(_S), d.rolling_max(w).over(_S)).fill_null(False).alias("_w"),
        (
            regular(d.quantile(0.25).over(_S), d.quantile(0.75).over(_S))
            & (d.count().over(_S) >= w)
            & (2 * pl.col("_twos") <= pl.len().over(_S))
        )
        .fill_null(False)
        .alias("_steady"),
    )
    has_prev, has_next = d.is_not_null(), d.shift(-1).over(_S).is_not_null()
    # a window ending `k` 0s later holds the spacing before this 0 when k < w, the one after it
    # when k >= 1 (the first 0 has none before, the last none after)
    covered = pl.any_horizontal(
        pl.col("_w").shift(-k).over(_S).fill_null(False)
        & (pl.lit(k >= 1) | ~has_next)
        & (pl.lit(k < w) | ~has_prev)
        for k in range(w + 1)
    )
    m = ((pl.col("ts_ms").max() - pl.col("ts_ms").min()) / step_ms / (pl.len() - 1)).over(_S)
    interval = step_ms * m / (m - 1)
    matches = (
        pl.lit(False)
        if confirm is None
        else (confirm > step_ms) & ((interval / confirm - 1).abs() <= lattice_match)
    )
    judged = zeros.filter(pl.col("_steady") | pl.col("_gok")).select(
        _S,
        "ts_ms",
        (covered & pl.col("_miss") & pl.col("_steady")).alias("_cad"),
        # half the typical spacing or less next to it: a 0 between two of the cadence's
        (pl.min_horizontal(d, d.shift(-1).over(_S)) <= d.median().over(_S) / 2).alias("_off"),
        (~matches).fill_null(True).alias("_u"),
    )
    df = df.join(judged, on=[_S, "ts_ms"], how="left", maintain_order="left")
    cad, off = pl.col("_cad").fill_null(False), pl.col("_off").fill_null(False)
    return df.with_columns(
        cad.alias("_cad"),
        (cad & pl.col("_u")).alias("_undet"),
        ((pl.col("_missed") & ~cad) | off).alias("_missed"),
    ).drop("_u", "_off")


def _local_interval(nz: pl.LazyFrame, gap: str, step_ms: int) -> pl.LazyFrame:
    """Per non-zero bucket n (rows sorted by series, ts; `_c` samples, `gap` ms since the previous
    non-zero bucket): `_I`/`_sl`, the interval and slowness that judge the gap ending at n, and
    `_It`/`_slt`, those for the open gap after n (trailing silence)."""
    k = LOCAL_GAPS
    g = pl.col(gap)
    med = g.rolling_median(window_size=2 * k + 1, center=True, min_samples=1).over(_S)
    kept = g.is_not_null() & (g <= HOLE_RATIO * med)
    parts = {
        "G": pl.when(kept).then(g).otherwise(0.0),
        "C": pl.when(kept).then(pl.col("_c")).otherwise(0.0),
        "L": (kept & (g > step_ms)).cast(pl.Float64),
        "N": kept.cast(pl.Float64),
    }
    nz = _now(nz.with_columns(e.alias(f"_k{p}") for p, e in parts.items()))
    glob = nz.group_by(_S).agg(
        *(pl.col(f"_k{p}").sum().alias(f"_glob{p}") for p in parts),
        pl.col("_c").median().alias("_typ"),
    )
    nz = nz.join(glob, on=_S, how="left", maintain_order="left")
    nz = nz.with_columns(pl.col(f"_k{p}").cum_sum().over(_S).alias(f"_s{p}") for p in parts)
    s = lambda p: pl.col(f"_s{p}")
    row, last = pl.int_range(pl.len()).over(_S), pl.len().over(_S) - 1
    nz = nz.with_columns(
        *(  # the k gaps ending here
            (s(p) - s(p).shift(k).over(_S).fill_null(0.0)).alias(f"_b{p}") for p in parts
        ),
        *(  # the k gaps after this one
            (s(p).shift(-k).over(_S).fill_null(s(p).last().over(_S)) - s(p)).alias(f"_a{p}")
            for p in parts
        ),
        *(  # the series' first and last k gaps (row 0 has no gap)
            s(p).head(k + 1).last().over(_S).alias(f"_F{p}") for p in parts
        ),
        *(
            (s(p).last().over(_S) - s(p).tail(k + 1).first().over(_S)).alias(f"_L{p}")
            for p in parts
        ),
    )
    nz = nz.with_columns(pl.col(f"_b{p}").shift(1).over(_S).alias(f"_p{p}") for p in parts)
    nz = _step_runs(nz, step_ms)

    def side_cols(x: str, min_gaps: float = LOCAL_MIN_GAPS) -> list[pl.Expr]:
        c = pl.col(f"_{x}C")
        valid = (pl.col(f"_{x}N") >= min_gaps).fill_null(False) & (c > 0).fill_null(False)
        i = pl.when(valid).then(pl.col(f"_{x}G") / c)
        slow = valid & (i > SLOW_MARGIN * step_ms) & (pl.col(f"_{x}L") >= SLOW_MIN_LONG)
        return [valid.alias(f"_v{x}"), i.alias(f"_i{x}"), slow.fill_null(False).alias(f"_s{x}")]

    # (each side's validity, interval and slowness as columns: the expressions below read them
    # several times, and a plan of their inlined trees is slow to build)
    nz = nz.with_columns(
        *side_cols("glob", 1), *(e for x in ("p", "a", "b", "F", "L") for e in side_cols(x))
    )

    def side(x: str) -> tuple[pl.Expr, pl.Expr, pl.Expr]:
        return pl.col(f"_v{x}"), pl.col(f"_i{x}"), pl.col(f"_s{x}")

    def cut_slow(x: str, edge: str, cut: pl.Expr) -> pl.Expr:
        """Slowness of a side cut short by the window edge: it rests on few gaps, where one
        sample spilled across its boundary moves the interval by 1/Σsamples (a step-rate series
        would read slow for a bucket and lose its spill pairing). Slow only when it still is with
        one more sample, or when the series' k gaps at that edge are."""
        valid, _, slow = side(x)
        one_more = pl.col(f"_{x}G") / (pl.col(f"_{x}C") + 1) > SLOW_MARGIN * step_ms
        robust = (slow & one_more).fill_null(False) | side(edge)[2]
        return pl.when(cut).then(valid & robust).otherwise(slow)

    _, gi, gs = side("glob")
    gi = pl.coalesce(gi, step_ms / pl.max_horizontal(pl.lit(1.0), pl.col("_typ")))
    pv, pi, _ = side("p")  # before the previous non-zero bucket
    av, ai, _ = side("a")  # after this one
    ps = cut_slow("p", "F", row <= k)
    as_ = cut_slow("a", "L", row + k > last)
    bv, bi, bs = side("b")
    # I: of the side nearer this gap's own time per sample (a gap at the new rate after a change,
    # or the old rate before it; a hole is further above both: the slower one). Slower than the
    # step if either side is, so estimates near SLOW_MARGIN do not flicker
    x = g / pl.col("_c")
    off = lambda i: (i / x).log().abs()
    after = ~pv | (av & (x.is_null() | (off(ai) < off(pi))).fill_null(False))
    # a gap in a step-rate run, next to a slower stretch or not, is not slower: the run's rate
    run, run_i = pl.col("_inrun"), pl.col("_Irun")
    return nz.select(
        _S,
        "ts_ms",
        pl.when(run)
        .then(run_i)
        .otherwise(pl.coalesce(pl.when(after).then(ai).otherwise(pi), gi))
        .alias("_I"),
        (pl.when(pv | av).then(ps | as_).otherwise(gs) & ~run).alias("_sl"),
        pl.when(run).then(run_i).otherwise(pl.coalesce(bi, gi)).alias("_It"),
        (pl.when(bv).then(bs).otherwise(gs) & ~run).alias("_slt"),
        gi.alias("_gi"),  # the series' own overall interval, for `_cadence`'s global check
    )


def _step_runs(nz: pl.LazyFrame, step_ms: int) -> pl.LazyFrame:
    """Stretches scraped at the step's rate (`_inrun`, with their interval `_Irun`), wherever they
    lie: the window edge or between slower stretches, e.g. 15s scrapes next to 60s ones at a 15s
    step. A one-sided neighbourhood reaching across the rate change reads slow, and a gap slower
    than the step if either side is, which would hide a scrape lost inside the stretch; so its
    gaps are not slower than the step (this only takes slowness away).

    A run is a maximal sequence of gaps, each at most two steps per sample and no two consecutive
    ones longer than the step: a lost scrape is one such long gap, next to step-length ones or to
    the longer gap that opens a slower stretch; a slower stretch has consecutive long gaps or
    longer ones, and bounds the run. A hole (one gap over two steps per sample), or two long
    gaps in a row (a loss, a sample, a loss; a loss next to the skip of a slightly slower
    cadence), with ordinary gaps on both sides lies in the run; the run's rate is judged without
    its holes. It counts with
    LOCAL_MIN_GAPS gaps when it is at the step's rate even with one sample fewer
    (Σgap / (Σsamples - 1) <= SLOW_MARGIN x step: its few gaps snap to whole steps, and a short
    slightly slower stretch must keep its cadence). A run of a series slower than the step by less
    than SLOW_MARGIN is the whole series, and is not slow either way. `nz` is sorted, with `_g` and
    `_c`."""
    x = pl.col("_g") / pl.col("_c")

    def near(name: str, k: int) -> pl.Expr:  # column `name` k rows later (k < 0: earlier)
        same = pl.col(_S).shift(-k) == pl.col(_S)
        return (same & pl.col(name).shift(-k)).fill_null(False)

    # (materialised in steps, shifted without a window: rows are sorted by series)
    nz = nz.with_columns(
        x.is_between(step_ms, 2 * step_ms, closed="right").fill_null(False).alias("_long"),
        (x > 2 * step_ms).fill_null(True).alias("_big"),  # the first row has no gap
        x.is_null().alias("_first"),
    )
    nz = nz.with_columns(
        (pl.col("_big") | (pl.col("_long") & (near("_long", -1) | near("_long", 1)))).alias("_cut")
    ).with_columns((~pl.col("_cut")).alias("_open"))
    # a hole (one gap over two steps), or two long gaps in a row (a loss, a sample, a loss; a
    # loss next to a skipped bucket), with ordinary gaps on both sides bridges them: the stretch
    # goes on across it. (A slower stretch only two gaps long reads as losses: the cautious side)
    one = ~pl.col("_first") & near("_open", -1) & near("_open", 1)
    two = pl.col("_long") & (
        (near("_long", 1) & near("_open", -1) & near("_open", 2))
        | (near("_long", -1) & near("_open", 1) & near("_open", -2))
    )
    nz = nz.with_columns(two.alias("_two"), one.alias("_one")).with_columns(
        (pl.col("_cut") & ~pl.col("_two")).alias("_cut"),
        (pl.col("_cut") & ~(pl.col("_one") | pl.col("_two"))).alias("_end"),
    )
    nz = nz.with_columns(pl.col("_end").cast(pl.Int32).cum_sum().over(_S).alias("_run"))
    # its rate from its gaps but holes: a hole is lost time, not cadence (two long gaps may be a
    # slower cadence's: they count, and a 25s one at 15s stays slower than the step)
    keep = lambda e: pl.when(~pl.col("_cut")).then(e).otherwise(0.0).sum().over(_S, "_run")
    g, c, n = keep(pl.col("_g")), keep(pl.col("_c")), keep(pl.lit(1.0))
    step_rate = (n >= LOCAL_MIN_GAPS) & (c > 1) & (g / (c - 1) <= SLOW_MARGIN * step_ms)
    # and locally: the LOCAL_GAPS gaps before or after it at the step's rate too, so a slower
    # stretch next to a step-rate one (1.5x, its long gaps isolated, or 1.67x, bridged pairs)
    # is not judged with it and keeps its cadence (it falls back to the neighbourhood rule)
    k = LOCAL_GAPS
    part = lambda e: pl.when(~pl.col("_cut")).then(e).otherwise(0.0)
    back = lambda e: part(e).rolling_sum(k, min_samples=1).over(_S)
    ahead = lambda e: part(e).reverse().rolling_sum(k, min_samples=1).reverse().over(_S)
    # (Σgap / Σsamples: the run's own check already took one sample off; a 1.1x stretch with a
    # loss next to a slower one still passes, a 1.5x one does not)
    rate_ok = lambda gg, cc: (cc > 1) & (gg / cc <= SLOW_MARGIN * step_ms)
    g_, c_ = pl.col("_g"), pl.col("_c")
    local = rate_ok(back(g_), back(c_)) | rate_ok(ahead(g_), ahead(c_))
    return nz.with_columns(
        (~pl.col("_end") & step_rate & local).fill_null(False).alias("_inrun"),
        (g / c).alias("_Irun"),
    ).drop("_cut", "_end", "_run", "_long", "_big", "_first", "_open", "_one", "_two")


def _spread(df: pl.LazyFrame, est: pl.LazyFrame, step_ms: int) -> pl.LazyFrame:
    """Per-gap estimates onto every bucket: a bucket takes the gap it lies in (the next non-zero
    bucket's), trailing buckets the open gap after the last one. Adds `_I` and `_slow`."""
    df = df.join(est, on=[_S, "ts_ms"], how="left", maintain_order="left")
    pick = lambda gap, tail: pl.coalesce(
        pl.col(gap).backward_fill().over(_S), pl.col(tail).forward_fill().over(_S)
    )
    return df.with_columns(
        pick("_I", "_It").fill_null(float(step_ms)).alias("_I"),
        pick("_sl", "_slt").fill_null(False).alias("_slow"),
        # a per-series constant: either fill direction reaches it from the nearest non-zero bucket
        pl.coalesce(pl.col("_gi").backward_fill().over(_S), pl.col("_gi").forward_fill().over(_S))
        .fill_null(float(step_ms))
        .alias("_gi"),
    ).drop("_sl", "_It", "_slt")


def _spilled(events: pl.DataFrame, step_ms: int) -> pl.LazyFrame:
    """At about one sample per bucket a scrape near a bucket boundary lands in the next or previous
    bucket: a 0 bucket and a 2 bucket, in either order with only 1s between (`_ev0`/`_ev2`; rows
    sorted by series, ts). Pairs each 0 with an adjacent 2; a 0 left unpaired is a lost scrape,
    except a last one still waiting for its 2 in a series seen spilling (the 2 may lie past the
    window end or inside a hole or UNKNOWN span, `_evx`, which also restarts the pairing). A 2
    opening a run (window start, after a reset) pairs with a 0 before it, out of sight: it is
    evidence of spilling but no credit for a later 0, unless the reset was a run of exactly two 0s
    (`_ev00`) right before it: a lost scrape next to a spilled one, whose 0 it pairs. Returns the paired 0 buckets with `_spill`
    = True."""
    ok_s: list[str] = []
    ok_t: list[int] = []
    cur, credit, pending, paired, fresh = None, False, None, False, True
    run_end = None
    rows = events.select(_S, "ts_ms", "_ev0", "_evx", "_ev00").iter_rows()
    for sid, t, is_zero, reset, pair_end in (*rows, (None,) * 5):
        if sid != cur:
            if pending is not None and paired:
                ok_s.append(cur)
                ok_t.append(pending)
            cur, credit, pending, paired, fresh = sid, False, None, False, True
            if sid is None:
                break
        if reset:
            if pending is not None and paired:
                ok_s.append(sid)
                ok_t.append(pending)
            credit, pending, fresh = False, None, True
            run_end = t if pair_end else None
            continue
        if not is_zero:
            if pending is not None:
                ok_s.append(sid)
                ok_t.append(pending)
                pending, paired = None, True
            elif fresh:
                if run_end is not None and t - run_end == step_ms:  # the spilled one of the two
                    ok_s.append(sid)
                    ok_t.append(run_end)
                paired = True
            else:
                credit = True
        elif credit:
            ok_s.append(sid)
            ok_t.append(t)
            credit, paired = False, True
        else:
            pending = t  # an earlier unpaired 0 stays a miss
        fresh, run_end = False, None
    return pl.LazyFrame(
        {_S: ok_s, "ts_ms": ok_t, "_spill": [True] * len(ok_s)},
        schema={_S: pl.String, "ts_ms": pl.Int64, "_spill": pl.Boolean},
    )


def _interval_change(df: pl.LazyFrame) -> tuple[pl.LazyFrame, pl.Expr]:
    """Series whose sample rate differs >= CHANGE_RATIO between the first and second half of their
    non-zero buckets: the half further from the series' baseline (typical count) gets
    INTERVAL_CHANGE. Only a flag: the states are unchanged. Returns df with helper bounds and the
    flag expression."""
    # (series with slower-than-step stretches show a 0/1 pattern there: _gap_interval_change)
    nz = _now(
        df.filter((pl.col("observed") > 0) & ~pl.col("_by_gap")).with_columns(
            (pl.int_range(pl.len()).over(_S) >= pl.len().over(_S) // 2).alias("_late")
        )
    )
    half = {
        h: nz.filter(pl.col("_late") == (h == "late"))
        .group_by(_S)
        .agg(
            pl.col("observed").median().alias(f"_m_{h}"),
            pl.col("observed").mean().alias(f"_mean_{h}"),
            pl.col("observed").quantile(0.25).alias(f"_q1_{h}"),
            pl.col("observed").quantile(0.75).alias(f"_q3_{h}"),
            pl.len().alias(f"_n_{h}"),
            pl.col("ts_ms").min().alias(f"_a_{h}"),
            pl.col("ts_ms").max().alias(f"_b_{h}"),
        )
        for h in ("early", "late")
    }
    exp = nz.group_by(_S).agg(pl.col("observed").median().clip(lower_bound=1.0).alias("_exp"))
    st = half["early"].join(half["late"], on=_S).join(exp, on=_S)
    lo = pl.min_horizontal("_mean_early", "_mean_late")
    hi = pl.max_horizontal("_mean_early", "_mean_late")
    # clear separation, not just a ratio: alternating low counts (2,1,2,1) are steady jitter
    separated = (
        pl.when(pl.col("_mean_late") >= pl.col("_mean_early"))
        .then(pl.col("_q1_late") > pl.col("_q3_early"))
        .otherwise(pl.col("_q1_early") > pl.col("_q3_late"))
    )
    dist = lambda m: (m / pl.col("_exp")).log().abs()
    late_is_odd = dist(pl.col("_m_late")) >= dist(pl.col("_m_early"))
    st = (
        st.filter(
            (pl.col("_n_early") >= CHANGE_MIN_BUCKETS)
            & (pl.col("_n_late") >= CHANGE_MIN_BUCKETS)
            & (hi >= CHANGE_RATIO * lo)
            & separated
        )
        .with_columns(
            pl.when(late_is_odd).then(pl.col("_a_late")).otherwise(pl.col("_a_early")).alias("_lo"),
            pl.when(late_is_odd).then(pl.col("_b_late")).otherwise(pl.col("_b_early")).alias("_hi"),
        )
        .select(_S, "_lo", "_hi")
    )
    df = df.join(st, on=_S, how="left", maintain_order="left")
    changed = pl.when(pl.col("ts_ms").is_between(pl.col("_lo"), pl.col("_hi"))).then(
        int(Flag.INTERVAL_CHANGE)
    )
    return df, changed.otherwise(0)


def _gap_interval_change(df: pl.LazyFrame) -> tuple[pl.LazyFrame, pl.Expr]:
    """Rate changes in series with a slower-than-step stretch, where 0/1 counts cannot show them:
    from the time per sample over the CHANGE_WINDOW non-zero buckets centred on each (Σgap /
    Σcount, holes left out). When that local interval spans >= CHANGE_RATIO, the buckets split at
    the geometric middle into a faster and a slower side; with CHANGE_MIN_BUCKETS each and clear
    separation (the slower side's lower quartile above the faster side's upper one, as for
    counts) the side covering less of the window gets INTERVAL_CHANGE, with the 0 buckets of its
    gaps. Only a flag."""
    nz = (
        df.filter(pl.col("observed") > 0)
        .with_columns(pl.col("ts_ms").diff().over(_S).cast(pl.Float64).alias("_gx"))
        .with_columns((pl.col("_gx") / pl.col("observed")).alias("_x"))
        .filter(pl.col("_by_gap") & pl.col("_x").is_not_null())
    )
    # smoothed as a rate (Σgap / Σsamples over the window), holes left out: a median of the
    # per-bucket values flips between the two snapped gaps of a steady ~1.5-step cadence
    g = pl.col("_gx")
    med = g.rolling_median(window_size=2 * LOCAL_GAPS + 1, center=True, min_samples=1)
    kept = g <= HOLE_RATIO * med.over(_S)
    roll = lambda e: (
        pl.when(kept).then(e).otherwise(0.0)
        .rolling_sum(window_size=CHANGE_WINDOW, center=True, min_samples=1)
        .over(_S)
    )  # fmt: skip
    nz = nz.with_columns((roll(g) / roll(pl.col("observed"))).alias("_mx")).filter(
        pl.col("_mx").is_finite()
    )
    nz = _now(
        nz.with_columns(
            (pl.col("_mx") >= (pl.col("_mx").min() * pl.col("_mx").max()).sqrt())
            .over(_S)
            .alias("_slower")
        )
    )
    sl = pl.col("_slower")
    st = (
        nz.group_by(_S)
        .agg(
            (pl.col("_mx").max() / pl.col("_mx").min()).alias("_ratio"),
            sl.sum().alias("_n_slow"),
            (~sl).sum().alias("_n_fast"),
            pl.col("_x").filter(sl).quantile(0.25).alias("_q1_slow"),
            pl.col("_x").filter(~sl).quantile(0.75).alias("_q3_fast"),
            pl.col("_gx").filter(sl).sum().alias("_t_slow"),
            pl.col("_gx").filter(~sl).sum().alias("_t_fast"),
        )
        .filter(
            (pl.col("_ratio") >= CHANGE_RATIO)
            & (pl.col("_n_slow") >= CHANGE_MIN_BUCKETS)
            & (pl.col("_n_fast") >= CHANGE_MIN_BUCKETS)
            & (pl.col("_q1_slow") > pl.col("_q3_fast"))
        )
        .select(_S, (pl.col("_t_slow") <= pl.col("_t_fast")).alias("_odd_slow"))
    )
    # (the first non-zero bucket has no gap: it takes the next one's side, as 0 buckets do)
    hit = nz.join(st, on=_S, how="left").select(
        _S, "ts_ms", (pl.col("_slower") == pl.col("_odd_slow")).fill_null(False).alias("_gchg")
    )
    df = df.join(hit, on=[_S, "ts_ms"], how="left", maintain_order="left").with_columns(
        pl.coalesce(
            pl.col("_gchg").backward_fill().over(_S), pl.col("_gchg").forward_fill().over(_S)
        ).alias("_gchg")
    )
    alive = pl.col("first_seen").is_not_null() & (pl.col("ts_ms") >= pl.col("first_seen"))
    hit_b = pl.col("_gchg").fill_null(False) & alive
    return df, pl.when(hit_b).then(int(Flag.INTERVAL_CHANGE)).otherwise(0)


GROUP_SCHEMA = pa.schema(
    [
        ("ts_ms", pa.int64()),
        ("group", pa.string()),
        ("alive", pa.int32()),
        ("reporting", pa.int32()),
        ("observed", pa.float64()),
        ("expected", pa.float64()),
        ("state", pa.uint8()),
        ("flags", pa.uint16()),
        ("silent", pa.list_(pa.string())),
    ]
)

_ALIVE = pl.col("state") != int(State.ABSENT)
# a CADENCE unknown is "OK, or one lost scrape" (§5.1): where anything else was seen it is a gap
# (PARTIAL, the flag kept), not an unknown for the whole coarse or group bucket; alone it stays
# unknown. Any other unknown is no information at all
_CADENCE = (pl.col("state") == int(State.UNKNOWN)) & ((pl.col("flags") & int(Flag.CADENCE)) != 0)
_SUSPECT = pl.col("state") == int(State.SUSPECT)
_HARD_UNKNOWN = (pl.col("state") == int(State.UNKNOWN)) & ~_CADENCE
# UNKNOWN is neither present nor missing (no trustworthy information): `compute` gives such a bucket
# observed = expected = 0, so the plain sums over alive buckets below leave it out of coverage
# (and coarsening stays associative); its state still shows.


def _classify(
    any_alive: pl.Expr,
    any_unknown: pl.Expr,
    nothing_seen: pl.Expr,
    any_gap: pl.Expr,
    any_suspect: pl.Expr,
) -> pl.Expr:
    """Shared by coarsen and merge; works from states, never re-applies jitter to sums."""
    return (
        pl.when(~any_alive)
        .then(int(State.ABSENT))
        .when(any_unknown)
        .then(int(State.UNKNOWN))
        .when(nothing_seen & any_suspect)
        .then(int(State.SUSPECT))
        .when(nothing_seen)
        .then(int(State.EMPTY))
        .when(any_gap)
        .then(int(State.PARTIAL))
        .otherwise(int(State.OK))
        .cast(pl.UInt8)
    )


def coarsen(states: pa.Table, new_step_ms: int) -> pa.Table:
    """Merge buckets into coarser ones ending at multiples of new_step_ms (as resample.rebucket)."""
    if states.num_rows == 0:
        return states
    k = new_step_ms
    out = (
        pl.from_arrow(states)
        .with_columns(((pl.col("ts_ms") + k - 1) // k * k).alias("ts_ms"))
        .group_by(["series_id", "ts_ms"])
        .agg(
            pl.col("observed").filter(_ALIVE).sum().alias("observed"),
            pl.col("expected").filter(_ALIVE).sum().alias("expected"),
            _ALIVE.any().alias("_alive"),
            _HARD_UNKNOWN.any().alias("_unknown"),
            _CADENCE.any().alias("_cadence"),
            _SUSPECT.any().alias("_suspect"),
            (
                pl.col("state").is_in([int(State.PARTIAL), int(State.EMPTY), int(State.SUSPECT)])
                | _CADENCE
            )
            .any()
            .alias("_gap"),
            # state-based, not observed == 0: a slower-than-step series' fine buckets are OK with
            # no samples inside their cadence
            pl.col("state").is_in([int(State.OK), int(State.PARTIAL)]).any().alias("_seen"),
            pl.col("flags").bitwise_or().alias("flags"),
        )
        .with_columns(
            _classify(
                pl.col("_alive"),
                pl.col("_unknown") | (pl.col("_cadence") & ~pl.col("_seen")),
                ~pl.col("_seen"),
                pl.col("_gap"),
                pl.col("_suspect"),
            ).alias("state")
        )
        .sort("series_id", "ts_ms")
        .select(STATE_SCHEMA.names)
    )
    return out.to_arrow().cast(STATE_SCHEMA)


def merge(states: pa.Table, group_of: Mapping[str, str]) -> pa.Table:
    """Combine member series per bucket (spec §5.2). Absent members are not in the denominator."""
    if states.num_rows == 0:
        return GROUP_SCHEMA.empty_table()
    reporting = pl.col("state").is_in([int(State.OK), int(State.PARTIAL)])
    out = (
        pl.from_arrow(states)
        .with_columns(
            pl.col("series_id").replace_strict(dict(group_of), default=None).alias("group")
        )
        .drop_nulls("group")
        .group_by(["group", "ts_ms"])
        .agg(
            _ALIVE.sum().cast(pl.Int32).alias("alive"),
            reporting.sum().cast(pl.Int32).alias("reporting"),
            pl.col("observed").filter(_ALIVE).sum().alias("observed"),
            pl.col("expected").filter(_ALIVE).sum().alias("expected"),
            _HARD_UNKNOWN.any().alias("_unknown"),
            _CADENCE.any().alias("_cadence"),
            _SUSPECT.any().alias("_suspect"),
            pl.col("flags").bitwise_or().alias("flags"),
            pl.col("series_id").filter(pl.col("state") == int(State.EMPTY)).sort().alias("silent"),
        )
        .with_columns(
            _classify(
                pl.col("alive") > 0,
                pl.col("_unknown") | (pl.col("_cadence") & (pl.col("reporting") == 0)),
                pl.col("reporting") == 0,
                pl.col("reporting") < pl.col("alive"),
                pl.col("_suspect"),
            ).alias("state")
        )
        .sort("group", "ts_ms")
        .select(GROUP_SCHEMA.names)
    )
    return out.to_arrow().cast(GROUP_SCHEMA)
