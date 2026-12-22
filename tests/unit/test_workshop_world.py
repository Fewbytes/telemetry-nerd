"""workshop-gen: the Nerd Shop world is a deterministic function of (seed, time) with the planted
lies (spec §4) at their truth.json windows. No network: ingestion adapters are checked as text."""

import json
import re
from datetime import UTC, datetime

import numpy as np
import pytest

from telemetry_nerd.devtools.workshop_gen import bulk_ndjson, exporter_response, render_live
from telemetry_nerd.devtools.workshop_world import (
    DAY_MS,
    SLOT_MS,
    Schedule,
    WorldConfig,
    WorldModel,
)

ANCHOR_MS = int(datetime(2026, 12, 1, tzinfo=UTC).timestamp() * 1000)
WORLD = WorldModel(WorldConfig(seed=7, anchor_ms=ANCHOR_MS))
TRUTH = WORLD.truth()


def collect(world: WorldModel, first_ms: int, last_ms: int, stride: int = 1) -> dict:
    """{(metric, sorted labels): (ts_ms, values)} for the slots covering [first_ms, last_ms]."""
    out = {}
    for s in world.series(world.slot_at(first_ms), world.slot_at(last_ms), stride):
        out[(s.metric, tuple(sorted(s.labels.items())))] = (s.ts_ms, s.values)
    return out


def get(data: dict, metric: str, **labels: str) -> tuple[np.ndarray, np.ndarray]:
    (key,) = [k for k in data if k[0] == metric and all((n, v) in k[1] for n, v in labels.items())]
    return data[key]


def test_world_is_a_pure_function_of_seed_and_time():
    start = TRUTH["lies"]["6"]["windows"][5]["start_ms"] - 600_000
    again = WorldModel(WorldConfig(seed=7, anchor_ms=ANCHOR_MS))
    other_seed = WorldModel(WorldConfig(seed=8, anchor_ms=ANCHOR_MS))
    a, b, c = (collect(w, start, start + 1_200_000) for w in (WORLD, again, other_seed))
    assert a.keys() == b.keys()
    assert all(np.array_equal(a[k][1], b[k][1]) for k in a)
    in_flight = (
        "http_server_active_requests",
        (
            ("instance", "checkout-0"),
            ("job", "checkout"),
            ("pod", "checkout-0"),
            ("service", "checkout"),
        ),
    )
    assert not np.array_equal(a[in_flight][1], c[in_flight][1])


def test_anchor_must_be_utc_midnight():
    with pytest.raises(ValueError, match="UTC midnight"):
        WorldConfig(seed=1, anchor_ms=ANCHOR_MS + 1)


def test_live_slot_matches_the_backfill_at_the_seam():
    now_ms = ANCHOR_MS + 5 * DAY_MS + 123_456
    slot = WORLD.slot_at(now_ms)
    backfilled = collect(WORLD, (slot - 10) * SLOT_MS, slot * SLOT_MS)
    live = {}
    for line in render_live(WORLD, now_ms).splitlines():
        if line.startswith("#"):
            continue
        name, labels, value = re.fullmatch(r"(\w+)\{(.*)\} (\S+)", line).groups()
        live[(name, tuple(sorted(re.findall(r'(\w+)="([^"]*)"', labels))))] = float(value)
    assert live, "live exposition is empty"
    for key, value in live.items():
        ts, values = backfilled[key]
        assert ts[-1] == slot * SLOT_MS
        assert values[-1] == value, key
    # counters never reset between the last backfilled slot and the live one
    ts, values = get(backfilled, "http_server_requests_total", pod="frontend-0", code="200")
    assert (np.diff(values) >= 0).all()


def test_live_exposition_declares_type_help_and_unit():
    text = render_live(WORLD, ANCHOR_MS + 3 * DAY_MS)
    assert "# TYPE http_server_request_duration_seconds histogram" in text
    assert "# UNIT container_memory_working_set_bytes bytes" in text
    assert "# HELP up " in text


def test_schedule_overlap_adds_up_to_the_window_duration():
    spike = Schedule(first_ms=5_000, period_ms=3 * 3_600_000, duration_ms=40_000)
    slots = np.arange(0, 3 * 3_600_000, SLOT_MS)
    assert spike.overlap_ms(slots).sum() == 40_000


def test_lie1_checkout_7_cpu_saturates_in_the_spike_window_only():
    windows = TRUTH["lies"]["1"]["windows"]
    assert len(windows) >= 100  # every ~3 h over the 14 days of history and a week ahead
    w = windows[10]
    data = collect(WORLD, w["start_ms"] - 120_000, w["end_ms"] + 120_000)
    ts, cpu = get(data, "container_cpu_usage_seconds_total", pod="checkout-7")
    cores = np.diff(cpu) / (SLOT_MS / 1000)
    inside = (ts[1:] + SLOT_MS > w["start_ms"]) & (ts[1:] < w["end_ms"])
    assert cores[inside].max() == pytest.approx(1.0)  # the limit of one core
    assert cores[~inside].max() < 0.5
    seconds_over_baseline = np.diff(cpu)[inside].sum() - cores[~inside].mean() * 15 * inside.sum()
    assert seconds_over_baseline == pytest.approx(40 * (1 - cores[~inside].mean()), rel=0.15)


def test_lie1_backfill_grid_keeps_the_saturation_at_full_resolution():
    """The backfill imports at 60 s, which would smear a 40 s saturation to ~2/3 of the limit;
    the fault slots it adds keep 15 s samples around every spike window (hka3.4)."""
    w = TRUTH["lies"]["1"]["windows"][10]
    first, last = WORLD.slot_at(w["start_ms"] - 600_000), WORLD.slot_at(w["end_ms"] + 600_000)
    coarse = {(s.metric, tuple(sorted(s.labels.items()))): (s.ts_ms, s.values)
              for s in WORLD.series(first, last, 4)}  # fmt: skip
    fine = {(s.metric, tuple(sorted(s.labels.items()))): (s.ts_ms, s.values)
            for s in WORLD.series(first, last, 4, WORLD.fault_slots(first, last))}  # fmt: skip

    def peak(data: dict) -> float:
        ts, cpu = get(data, "container_cpu_usage_seconds_total", pod="checkout-7")
        return float((np.diff(cpu) / (np.diff(ts) / 1000)).max())

    assert peak(coarse) < 0.8
    assert peak(fine) == pytest.approx(1.0)
    ts, _ = get(fine, "container_cpu_usage_seconds_total", pod="checkout-7")
    assert np.all(np.diff(ts) > 0)  # sorted, no duplicate timestamps
    assert len(ts) < len(get(coarse, "container_cpu_usage_seconds_total", pod="checkout-7")[0]) + 12


def test_fault_slots_cover_every_spike_window_with_a_margin():
    first, last = WORLD.first_slot, WORLD.slot_at(ANCHOR_MS) - 1
    slots = set(WORLD.fault_slots(first, last).tolist())
    for w in TRUTH["lies"]["1"]["windows"]:
        if w["end_ms"] <= ANCHOR_MS:
            for t in range(w["start_ms"] - 2 * SLOT_MS, w["end_ms"] + 2 * SLOT_MS, SLOT_MS):
                assert t // SLOT_MS in slots
    assert all(first <= x <= last for x in slots)


def test_lie2_payment_3_goes_silent_at_its_windows_and_reports_up_zero():
    (once,) = [
        w for w in TRUTH["lies"]["2"]["windows"] if w["end_ms"] - w["start_ms"] == 38 * 60_000
    ]
    assert once["end_ms"] - once["start_ms"] == 38 * 60_000
    assert once["start_ms"] == ANCHOR_MS - DAY_MS + 14 * 3_600_000 + 3 * 60_000
    data = collect(WORLD, once["start_ms"] - 60_000, once["end_ms"] + 60_000)
    up_ts, up = get(data, "up", instance="payment-3")
    req_ts, _ = get(data, "http_server_requests_total", pod="payment-3", code="200")
    dead = (up_ts >= once["start_ms"]) & (up_ts < once["end_ms"])
    assert dead.sum() == 152 and (up[dead] == 0).all() and (up[~dead] == 1).all()
    assert not set(req_ts) & set(up_ts[dead])
    assert get(data, "up", instance="payment-2")[1].min() == 1  # the rest of the fleet is alive
    hourly = TRUTH["lies"]["2"]["windows"][5]
    assert hourly["end_ms"] - hourly["start_ms"] == 10 * 60_000


def test_lie7_cart_2_loses_about_half_its_scrapes_inside_the_flaky_windows_only():
    w = TRUTH["lies"]["7"]["windows"][3]
    data = collect(WORLD, w["start_ms"] - 600_000, w["end_ms"] + 600_000)
    up_ts, up = get(data, "up", instance="cart-2")
    req_ts, _ = get(data, "http_server_requests_total", pod="cart-2", code="200")
    inside = (up_ts >= w["start_ms"]) & (up_ts < w["end_ms"])
    assert (up[inside] == 0).mean() == pytest.approx(0.5, abs=0.1)
    assert (up[~inside] == 1).all()
    assert set(req_ts) == set(up_ts[up == 1])
    assert get(data, "up", instance="cart-1")[1].min() == 1


def test_lie3_frontend_error_ratio_steps_from_0_20_to_0_21_percent():
    shift = TRUTH["lies"]["3"]["shift_ms"]
    data = collect(WORLD, WORLD.config.epoch_ms, shift + 3 * DAY_MS - SLOT_MS, stride=96)

    def ratio(first_ms: int, last_ms: int) -> float:
        errors = total = 0.0
        for pod in range(8):
            ts, ok = get(data, "http_server_requests_total", pod=f"frontend-{pod}", code="200")
            _, bad = get(data, "http_server_requests_total", pod=f"frontend-{pod}", code="500")
            a, b = np.searchsorted(ts, [first_ms, last_ms])
            errors += bad[b - 1] - bad[a]
            total += ok[b - 1] - ok[a] + bad[b - 1] - bad[a]
        return errors / total

    assert ratio(WORLD.config.epoch_ms, shift - DAY_MS) == pytest.approx(0.0020, abs=2e-5)
    assert ratio(shift + DAY_MS, shift + 3 * DAY_MS - DAY_MS // 2) == pytest.approx(
        0.0021, abs=2e-5
    )


def test_lie4_checkout_11_is_four_times_slower_with_two_percent_of_traffic():
    end = WORLD.config.epoch_ms + 2 * DAY_MS
    data = collect(WORLD, end - SLOT_MS, end)

    def mean_latency_and_requests(pod: str) -> tuple[float, float]:
        _, total = get(data, "http_server_request_duration_seconds_sum", pod=pod)
        _, count = get(data, "http_server_request_duration_seconds_count", pod=pod)
        return total[-1] / count[-1], count[-1]

    slow, slow_requests = mean_latency_and_requests("checkout-11")
    fast, fast_requests = mean_latency_and_requests("checkout-0")
    assert slow / fast == pytest.approx(4.0, rel=0.05)
    assert slow_requests / (slow_requests + 11 * fast_requests) == pytest.approx(0.02, rel=0.1)


def test_lie5_three_percent_of_checkout_access_logs_take_the_slow_path():
    first = WORLD.slot_at(ANCHOR_MS - DAY_MS)
    docs = [  # outside the hourly incident, and not the deliberately slow pod of lie 4
        d
        for d in WORLD.access_log_docs(first, first + 1_439, sample_rate=0.05)
        if d["service"] == "checkout"
        and d["pod"] != "checkout-11"
        and not 20 <= int(d["@timestamp"][14:16]) <= 33
    ]
    assert len(docs) > 10_000
    slow_share = np.mean([d["duration_ms"] > 800 for d in docs])
    assert slow_share == pytest.approx(0.03, abs=0.01)
    durations = [d["duration_ms"] for d in docs]
    assert np.percentile(durations, 99) > 3 * np.mean(durations)  # the average hides the tail
    assert {"@timestamp", "pod", "route", "status", "start", "end", "in_flight"} <= docs[0].keys()


def test_access_log_documents_are_deterministic_and_bulk_encoded_by_day():
    first = WORLD.slot_at(ANCHOR_MS - DAY_MS)
    a = list(WORLD.access_log_docs(first, first + 20, sample_rate=0.05))
    assert a == list(WORLD.access_log_docs(first, first + 20, sample_rate=0.05))
    assert len({d["_id"] for d in a}) == len(a)
    lines = bulk_ndjson(a[:2]).decode().splitlines()
    assert json.loads(lines[0])["index"]["_index"] == "nerdshop-access-2026.11.30"
    assert "_id" not in json.loads(lines[1])


def test_lie6_incident_raises_checkout_in_flight_with_flat_arrivals_and_littles_law():
    w = TRUTH["lies"]["6"]["windows"][50]
    assert w["start_ms"] % 3_600_000 == 20 * 60_000 and w["end_ms"] - w["start_ms"] == 12 * 60_000
    assert TRUTH["lies"]["6"]["red_herring"]["windows"][50]["start_ms"] % 3_600_000 == 18 * 60_000
    data = collect(WORLD, w["start_ms"] - 20 * 60_000, w["end_ms"] + 10 * 60_000)
    ts = get(data, "up", instance="checkout-0")[0]
    inside = (ts >= w["start_ms"]) & (ts < w["end_ms"])
    before = (ts >= w["start_ms"] - 10 * 60_000) & (ts < w["start_ms"])

    in_flight = sum(
        get(data, "http_server_active_requests", pod=f"checkout-{i}")[1] for i in range(12)
    )
    arrivals = sum(
        np.diff(
            get(data, "http_server_requests_total", pod=f"checkout-{i}", code="200")[1], prepend=0
        )
        for i in range(12)
    )
    assert in_flight[inside].mean() / in_flight[before].mean() == pytest.approx(1.9, rel=0.1)
    assert arrivals[inside][1:].mean() / arrivals[before][1:].mean() == pytest.approx(1.0, rel=0.05)

    # Little's law with the independent instrument: L = lambda W
    latency_sum = sum(
        get(data, "http_server_request_duration_seconds_sum", pod=f"checkout-{i}")[1]
        for i in range(12)
    )
    little = np.diff(latency_sum, prepend=latency_sum[0]) / (SLOT_MS / 1000)
    assert little[inside][1:].mean() == pytest.approx(in_flight[inside][1:].mean(), rel=0.1)


def test_exporter_serves_metrics_truth_and_health_and_rejects_other_paths():
    now = ANCHOR_MS + DAY_MS
    assert exporter_response(WORLD, "/metrics", now)[0] == 200
    assert json.loads(exporter_response(WORLD, "/truth", now)[2]) == TRUTH
    assert exporter_response(WORLD, "/healthz", now)[2] == b"ok\n"
    assert exporter_response(WORLD, "/nope", now)[0] == 404


def test_every_series_of_a_pod_carries_the_job_and_instance_that_up_has():
    data = collect(WORLD, ANCHOR_MS, ANCHOR_MS + 60_000)
    up_identities = {
        dict(labels)["instance"]: dict(labels)["job"] for m, labels in data if m == "up"
    }
    for metric, labels in data:
        pod = dict(labels)["pod"] if "pod" in dict(labels) else dict(labels)["instance"]
        assert dict(labels).get("instance") == pod, f"{metric} {labels} lacks instance={pod}"
        assert dict(labels).get("job") == up_identities[pod], f"{metric} {labels} lacks the job"


def test_ship_logs_indexes_each_completed_slot_once_and_retries_a_failed_round(monkeypatch):
    from telemetry_nerd.devtools import workshop_gen

    clock = [ANCHOR_MS + 10 * SLOT_MS + 1]
    calls: list[tuple[int, int]] = []
    fail = [True, False, False, False]

    def fake_docs(first, last, sample_rate):
        calls.append((first, last))
        return iter(())

    def fake_index(es_url, docs):
        list(docs)
        if fail.pop(0):
            raise RuntimeError("es down")

    def sleep(seconds):
        clock[0] += int(seconds * 1000)

    monkeypatch.setattr(WORLD, "access_log_docs", fake_docs)
    monkeypatch.setattr(workshop_gen, "index_access_logs", fake_index)
    monkeypatch.setattr(workshop_gen, "ensure_deploy_index", lambda es_url: None)
    workshop_gen.ship_access_logs(
        WORLD, "http://es", lambda: clock[0], days=1, sample_rate=0.01, period_s=30, sleep=sleep,
        rounds=4,
    )  # fmt: skip
    start = WORLD.slot_at(ANCHOR_MS + 10 * SLOT_MS + 1 - DAY_MS)
    now = WORLD.slot_at(ANCHOR_MS + 10 * SLOT_MS + 1)
    # round 1 fails and round 2 retries from the same slot; then each round picks up 2 new slots
    assert calls == [(start, now - 1), (start, now + 1), (now + 2, now + 3), (now + 4, now + 5)]


def test_lie8_the_payment_release_degrades_the_tail_not_the_median_and_is_logged():
    lie = TRUTH["lies"]["8"]
    rel = lie["pods"]["payment-0"]
    assert lie["pods"]["payment-5"] - rel == 5 * 120_000
    day = rel - 13 * 3_600_000  # the release day's midnight
    docs = [  # payment logs of the release day, outside the hourly incident
        d
        for d in WORLD.access_log_docs(WORLD.slot_at(day), WORLD.slot_at(day + DAY_MS) - 1, 0.05)
        if d["service"] == "payment" and not 20 <= int(d["@timestamp"][14:16]) <= 33
    ]
    t = np.array([_ms(d["@timestamp"]) for d in docs])
    dur = np.array([d["duration_ms"] for d in docs])
    before, after = t < rel, t >= rel + 6 * 120_000
    assert {d["version"] for d, b in zip(docs, before, strict=True) if b} == {lie["from"]}
    assert {d["version"] for d, a in zip(docs, after, strict=True) if a} == {lie["to"]}
    assert np.median(dur[after]) == pytest.approx(np.median(dur[before]), rel=0.05)
    assert np.mean(dur[before] > 400) < 0.002
    assert np.mean(dur[after] > 400) == pytest.approx(0.03, abs=0.01)
    # build_info switches version at the pod's release time; the metric's tail moves with it
    data = collect(WORLD, rel - 600_000, rel + 600_000)
    old_ts, _ = get(data, "nerdshop_build_info", pod="payment-0", version=lie["from"])
    new_ts, _ = get(data, "nerdshop_build_info", pod="payment-0", version=lie["to"])
    assert old_ts.max() < rel <= new_ts.min()
    assert len(get(data, "nerdshop_build_info", pod="cart-0")[0]) == len(old_ts) + len(new_ts)
    # one deploy event per pod, in its own index
    events = list(WORLD.deploy_events(day, day + DAY_MS))
    assert [_ms(e["@timestamp"]) for e in events] == sorted(lie["pods"].values())
    assert list(WORLD.deploy_events(day, rel)) == []
    head = json.loads(bulk_ndjson(events[:1]).decode().splitlines()[0])["index"]
    assert head == {"_index": "nerdshop-deploys", "_id": "deploy-payment-0-v1.15.0"}


def _ms(iso: str) -> int:
    return int(datetime.fromisoformat(iso).timestamp() * 1000)
