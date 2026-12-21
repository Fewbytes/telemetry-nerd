import pyarrow as pa

from telemetry_nerd.core.coverage_check import claim_coverage
from telemetry_nerd.model.bucket_state import LONG_GAP_MS, STATE_SCHEMA, Flag, State

STEP = 60_000


def table(states, obs=None):
    n = len(states)
    obs = obs or [4.0 if s == State.OK else 0.0 for s in states]
    return pa.table({"ts_ms": [(i + 1) * STEP for i in range(n)], "series_id": ["a"] * n,
                     "observed": obs, "expected": [4.0] * n, "state": [int(s) for s in states],
                     "flags": [0] * n}, schema=STATE_SCHEMA)  # fmt: skip


def test_clean_window_passes():
    assert claim_coverage(table([State.OK] * 4), 0, 4 * STEP, STEP) == []


def test_unknown_in_window_blocks():
    [c] = claim_coverage(table([State.OK, State.UNKNOWN, State.OK]), 0, 3 * STEP, STEP)
    assert (c.code, c.severity) == ("untrusted_data", "blocks_claim")


def test_unknown_outside_window_is_ignored():
    assert claim_coverage(table([State.OK, State.OK, State.UNKNOWN]), 0, 2 * STEP, STEP) == []


def test_mostly_missing_blocks_and_little_missing_warns():
    [c] = claim_coverage(table([State.EMPTY, State.EMPTY, State.OK]), 0, 3 * STEP, STEP)
    assert c.severity == "blocks_claim"
    [c] = claim_coverage(table([State.EMPTY, State.OK, State.OK, State.OK]), 0, 4 * STEP, STEP)
    assert (c.code, c.severity) == ("missing_data", "warn")


def test_window_outside_the_data_blocks():
    [c] = claim_coverage(table([State.OK] * 3), 10 * STEP, 12 * STEP, STEP)
    assert (c.code, c.severity) == ("missing_data", "blocks_claim")


def test_window_over_only_absent_buckets_blocks():
    [c] = claim_coverage(table([State.ABSENT, State.ABSENT, State.OK]), 0, 2 * STEP, STEP)
    assert (c.code, c.severity) == ("missing_data", "blocks_claim")


def test_claim_inside_one_ok_bucket_overlaps_it():
    # bucket (60s, 120s] is OK; claim (70s, 110s] lies strictly inside it
    assert claim_coverage(table([State.OK, State.OK]), 70_000, 110_000, STEP) == []


def test_claim_touching_a_bucket_only_at_its_edge_does_not_overlap():
    [c] = claim_coverage(table([State.OK]), STEP, 2 * STEP, STEP)  # bucket (0,60s] ends at start
    assert c.severity == "blocks_claim"


# --- per series over scope.selector (telemetry-nerd-wog) ---------------------------------------
N = 30  # buckets of one minute
PODS = [f"p{i:02d}" for i in range(20)]
LABELS = {p: {"job": "api", "pod": p} for p in PODS}


def rejoin_flags(states):
    """Flags as bucket_state sets them at this step: LEFT_AND_REJOINED on an EMPTY run bounded by
    OK buckets and at least LONG_GAP_MS long (the series interval, 15 s, is far below it)."""
    flags, i = [0] * len(states), 0
    while i < len(states):
        j = i
        while j < len(states) and states[j] == State.EMPTY:
            j += 1
        bounded = j > i > 0 and j < len(states) and states[i - 1] == states[j] == State.OK
        if bounded and (j - i) * STEP >= LONG_GAP_MS:
            flags[i:j] = [int(Flag.LEFT_AND_REJOINED)] * (j - i)
        i = max(j, i + 1)
    return flags


def fleet(**special):
    """20 pods x N one-minute buckets, all OK unless `special[pod]` = list of N states."""
    rows = {"ts_ms": [], "series_id": [], "observed": [], "expected": [], "state": [], "flags": []}
    for p in PODS:
        states = special.get(p, [State.OK] * N)
        for i, (s, f) in enumerate(zip(states, rejoin_flags(states), strict=True)):
            rows["ts_ms"].append((i + 1) * STEP)
            rows["series_id"].append(p)
            rows["observed"].append(4.0 if s == State.OK else 0.0)
            rows["expected"].append(4.0)
            rows["state"].append(int(s))
            rows["flags"].append(f)
    return pa.Table.from_pydict(rows, schema=STATE_SCHEMA)


SILENT = [State.OK] * 5 + [State.EMPTY] * 20 + [State.OK] * 5  # buckets 6..25 empty
W = (5 * STEP, 25 * STEP)  # claim window: exactly the silent stretch


def check(states, selector, window=W, labels=LABELS, metric="up"):
    return claim_coverage(states, *window, STEP, labels=labels, selector=selector, metric=metric)


def codes(out):
    return {c.code: c for c in out}


def test_claim_on_a_silent_pod_blocks_and_on_a_healthy_one_passes():
    states = fleet(p03=SILENT)
    [c] = check(states, 'up{pod="p03"}')
    assert c.severity == "blocks_claim" and 'pod="p03"} has no samples' in c.message
    assert "left and rejoined" in c.message  # bounded by samples on both sides, 20 min
    assert check(states, 'up{pod="p04"}') == []


def test_fleet_claim_with_two_silent_pods_warns_naming_both():
    out = codes(check(fleet(p03=SILENT, p11=SILENT), 'up{job="api"}'))
    c = out["missing_data"]
    assert c.severity == "warn" and c.message.startswith("2 of 20 series")
    assert '{pod="p03"}' in c.message and '{pod="p11"}' in c.message
    assert c.where.series == ["p03", "p11"]
    assert "membership" not in out  # a bounded gap is no membership change


def test_fleet_claim_with_most_pods_silent_blocks():
    [c] = check(fleet(**{p: SILENT for p in PODS[:11]}), "up")
    assert c.severity == "blocks_claim" and c.message.startswith("11 of 20 series")
    assert "and 1 more" in c.message  # names capped at MAX_NAMED
    out = check(fleet(**{p: SILENT for p in PODS[:10]}), "up")  # exactly half: rests on 10
    assert {c.severity for c in out} == {"warn"}


def test_late_born_and_early_ended_pods_are_not_missing_in_a_fleet_claim():
    born = [State.ABSENT] * 10 + [State.OK] * 20
    ended = [State.OK] * 15 + [State.EMPTY] * 15
    [c] = check(fleet(p01=born, p02=ended), "up")
    assert (c.code, c.severity) == ("membership", "warn")
    assert "no samples before 1970-01-01T00:11:00+00:00 in this evidence" in c.message
    assert "may not have existed yet" in c.message
    assert "no samples since 1970-01-01T00:15:00+00:00" in c.message
    assert "may return after the window" in c.message
    assert "count by (pod) (up)" in c.message  # the membership hint
    assert c.where.series == ["p01", "p02"]


def test_short_trailing_silence_is_missing_data_not_membership():
    short = [State.OK] * 27 + [State.EMPTY] * 3  # 3 min < LONG_GAP_MS
    out = codes(check(fleet(p02=short), "up", (0, N * STEP)))
    assert "membership" not in out
    assert out["missing_data"].message.startswith("1 of 20 series have fewer samples")


def test_single_pod_claim_counts_time_outside_its_samples_as_unobserved():
    ended = [State.OK] * 8 + [State.EMPTY] * 22
    [c] = check(fleet(p02=ended), 'up{pod="p02"}')
    assert c.severity == "blocks_claim" and "no samples since" in c.message
    assert "To tell, check whether it has samples over a wider window" in c.message
    assert 'count by (pod) (up{pod="p02"})' in c.message
    born = [State.ABSENT] * 20 + [State.OK] * 10
    [c] = check(fleet(p01=born), 'up{pod="p01"}')
    assert c.severity == "blocks_claim" and "no samples before" in c.message
    assert "missing" not in c.message and "born" not in c.message


def test_unknown_on_another_pod_does_not_block_a_single_pod_claim():
    states = fleet(p07=[State.OK] * 10 + [State.UNKNOWN] * 5 + [State.OK] * 15)
    assert check(states, 'up{pod="p01"}') == []
    [c] = check(states, 'up{pod="p07"}')
    assert (c.code, c.severity) == ("untrusted_data", "blocks_claim")
    [c] = check(states, "up")
    assert (c.code, c.severity) == ("untrusted_data", "warn") and '{pod="p07"}' in c.message


def test_unknown_before_the_first_sample_on_every_pod_blocks_a_fleet_claim():
    # a failed fetch at the window start beats absent: no first sample, no span, no membership
    head = [State.UNKNOWN] * 10 + [State.OK] * 20
    [c] = check(fleet(**{p: head for p in PODS}), "up", (0, N * STEP))
    assert (c.code, c.severity) == ("untrusted_data", "blocks_claim")
    assert c.message.startswith("20 of 20 series")


def test_a_ratio_selector_is_read_whole():
    # q1p: both sides pin pod="p03"; the claim is about p03 alone
    out = codes(check(fleet(p03=SILENT), 'up{pod="p03"} / on(pod) other{pod="p03"}'))
    assert out["missing_data"].message.startswith('{job="api", pod="p03"} has no samples')
    assert "scope_undetermined" not in out


def test_unparseable_selector_falls_back_to_every_series_and_says_so():
    sel = 'label_replace(up{pod="p03"}, "x", "$1", "pod", "(.*)")'
    out = codes(check(fleet(p03=SILENT), sel))
    assert out["missing_data"].message.startswith("1 of 20 series")
    note = out["scope_undetermined"]
    assert note.severity == "warn" and note.message.startswith("scope undetermined")
    assert "checked over every evidence series" in note.message


def test_selector_notes_survive_clean_data():
    agg = {"j": {"job": "api"}}  # evidence: sum by (job) (up)
    states = pa.table({"ts_ms": [STEP], "series_id": ["j"], "observed": [4.0], "expected": [4.0],
                       "state": [0], "flags": [0]}, schema=STATE_SCHEMA)  # fmt: skip
    out = codes(check(states, 'up{pod="p03"}', (0, STEP), labels=agg, metric=None))
    assert set(out) == {"claim_scope", "labels_unchecked"}
    c = out["claim_scope"]
    assert c.severity == "warn"
    assert 'pod="p03" not applied' in c.message and "__name__" in c.message


def test_selector_matching_no_evidence_series_blocks():
    [c] = check(fleet(), 'up{pod="nope"}')
    assert (c.code, c.severity) == ("scope_mismatch", "blocks_claim")
    [c] = check(fleet(), 'down{pod="p01"}')
    assert (c.code, c.severity) == ("metric_mismatch", "blocks_claim")
    assert "metric 'up'" in c.message
    [c] = check(fleet(), "rate(down[5m])")  # a bare name inside a call
    assert c.code == "metric_mismatch"
    [c] = check(fleet(), "down OFFSET 5m")  # keywords are case-insensitive
    assert c.code == "metric_mismatch"
    [c] = check(fleet(), 'up{pod="nope"}', metric=None)  # unknown metric, labels still checked
    assert c.code == "scope_mismatch"


def test_selector_forms():
    states = fleet(p03=SILENT)
    assert check(states, 'rate(up{pod=~"p0[4-9]"}[5m])') == []  # anchored regex, inside rate
    assert check(states, 'sum by (pod) (rate(up{pod!="p03"}[5m]))') == []
    assert check(states, 'up{pod!="p03"} offset 5m') == []
    assert check(states, 'max_over_time(up{pod!="p03"}[10m:1m])') == []  # subquery
    assert check(states, 'up{pod!="p03"} @ 1700000000') == []
    assert check(states, 'up{pod=~"p0"}')[0].code == "scope_mismatch"  # anchored
    [c] = check(states, 'up{pod!~"p0[0-24-9]|p1."}')  # only p03
    assert c.severity == "blocks_claim"
    out = codes(check(states, 'up{pod="p03", zone="eu"}'))  # zone carried by no series
    assert out["missing_data"].severity == "blocks_claim"
    assert "zone" in out["claim_scope"].message
    assert check(states, 'up{pod!="p03", zone=~".*"}') == []  # moot on a missing label
    assert check(states, 'up{pod!="p03", zone!="x"}') == []


def test_long_mid_gap_reads_as_left_and_rejoined():
    gap = [State.OK] * 8 + [State.EMPTY] * 6 + [State.OK] * 16  # 6 min, bounded by samples
    [c] = check(fleet(p05=gap), 'up{pod="p05"}', (0, N * STEP))
    assert c.severity == "warn"
    assert (
        "left and rejoined: no samples for 6m (1970-01-01T00:08:00+00:00–1970-01-01T00:14:00+00:00)"
        in c.message
    )
    assert "not distinguished" not in c.message
    short = [State.OK] * 8 + [State.EMPTY] * 2 + [State.OK] * 20
    [c] = check(fleet(p05=short), 'up{pod="p05"}', (0, N * STEP))
    assert "rejoined" not in c.message
    partial, gaps = check(fleet(p05=gap), "up", (0, N * STEP))
    assert partial.message.startswith("1 of 20 series have fewer samples")
    assert gaps.code == "left_and_rejoined" and gaps.message.startswith(
        "Series that left and rejoined"
    )
    assert "rejoined" in gaps.message and gaps.where.series == ["p05"]


def test_short_leading_silence_is_missing_data_not_membership():
    short = [State.ABSENT] * 3 + [State.OK] * 27  # 3 min < LONG_GAP_MS
    out = codes(check(fleet(p02=short), "up", (0, N * STEP)))
    assert "membership" not in out
    assert out["missing_data"].message.startswith("1 of 20 series have fewer samples")


def test_series_first_seen_after_the_window_is_named_not_dropped():
    late = [State.ABSENT] * 27 + [State.OK] * 3
    [c] = check(fleet(p09=late), "up")
    assert c.code == "membership" and c.where.series == ["p09"]
    assert '{pod="p09"}: no samples before 1970-01-01T00:28:00+00:00 in this evidence' in c.message
