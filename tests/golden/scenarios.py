"""Series the corpus script imports into the fixture source, beside its seeded demo series.

Every generator is a pure function of its arguments and a fixed seed (no wall clock): the corpus
runs with a frozen "now" (golden.FROZEN_NOW_MS), and each scenario ends on a whole step before it.
Ports of the e2e specs' own imports (littles-raw, binding-group, seasonal, fleet, spc).
"""

from __future__ import annotations

import math
import random

from telemetry_nerd.devtools.synthetic import exposition, spc_demo_text

DAY_MS = 86_400_000
HOUR_MS = 3_600_000


def _lines(metric: str, labels: dict[str, str], pts) -> str:
    return exposition(metric, labels, pts)


def littles(prefix: str, end_ms: int, step_ms: int = 15_000, n: int = 240) -> str:
    """Arrivals counter, latency _sum/_count and a concurrency gauge with a load peak."""
    rng = random.Random(3)
    start = end_ms - (n - 1) * step_ms
    arrivals = lat_sum = lat_count = 0.0
    a, s, c, q = [], [], [], []
    for i in range(n):
        t = start + i * step_ms
        peak = 160 <= i < 190
        rate = 20 + 8 * math.sin(i / 25) + (25 if peak else 0)
        w = 0.2 + (0.35 if peak else 0)
        reqs = rate * step_ms / 1000
        arrivals += reqs
        lat_sum += reqs * w
        lat_count += reqs
        conc = max(0.0, rate * w + (rng.random() - 0.5) * 2)
        a.append((t, round(arrivals, 3)))
        s.append((t, round(lat_sum, 3)))
        c.append((t, round(lat_count, 3)))
        q.append((t, round(conc, 3)))
    return (
        _lines(f"{prefix}_arrivals_total", {}, a)
        + _lines(f"{prefix}_latency_seconds_sum", {}, s)
        + _lines(f"{prefix}_latency_seconds_count", {}, c)
        + _lines(f"{prefix}_concurrency", {}, q)
    )


LE = ("0.05", "0.1", "0.25", "0.5", "1", "2.5", "+Inf")
SHARE = (0.30, 0.55, 0.80, 0.92, 0.98, 0.995, 1.0)


def red_use(prefix: str, end_ms: int, step_ms: int = 30_000, n: int = 360) -> str:
    """A RED service pair (requests by code, duration histogram, in-flight) and a USE disk pair."""
    start = end_ms - (n - 1) * step_ms
    out: list[str] = []
    for svc_i, svc in enumerate(("checkout", "cart")):
        good = bad = cnt = total = 0.0
        req_ok, req_bad, inflight = [], [], []
        buckets: dict[str, list] = {le: [] for le in LE}
        count, sums = [], []
        for i in range(n):
            t = start + i * step_ms
            burst = 250 <= i < 280 and svc_i == 0
            rps = 40 + 10 * math.sin(i / 30 + svc_i)
            reqs = rps * step_ms / 1000
            good += reqs * (0.97 if burst else 0.995)
            bad += reqs * (0.03 if burst else 0.005)
            cnt += reqs
            total += reqs * (0.4 if burst else 0.12)
            req_ok.append((t, round(good, 1)))
            req_bad.append((t, round(bad, 1)))
            for k, le in enumerate(LE):
                share = SHARE[k] * 0.6 if burst and k < 4 else SHARE[k]
                buckets[le].append((t, round(cnt * share, 1)))
            count.append((t, round(cnt, 1)))
            sums.append((t, round(total, 2)))
            inflight.append((t, round(rps * 0.15 * (3 if burst else 1), 2)))
        out.append(_lines(f"{prefix}_http_requests_total", {"service": svc, "code": "200"}, req_ok))
        out.append(
            _lines(f"{prefix}_http_requests_total", {"service": svc, "code": "500"}, req_bad)
        )
        for le in LE:
            out.append(
                _lines(
                    f"{prefix}_http_request_duration_seconds_bucket",
                    {"service": svc, "le": le},
                    buckets[le],
                )
            )
        out.append(_lines(f"{prefix}_http_request_duration_seconds_count", {"service": svc}, count))
        out.append(_lines(f"{prefix}_http_request_duration_seconds_sum", {"service": svc}, sums))
        out.append(_lines(f"{prefix}_http_requests_in_flight", {"service": svc}, inflight))
    for h, host in enumerate(("db-1", "db-2")):
        util, depth, limit = [], [], []
        for i in range(n):
            t = start + i * step_ms
            u = 0.45 + 0.25 * math.sin(i / 50 + h) + (0.2 if 250 <= i < 280 else 0)
            u = min(u, 0.99)
            util.append((t, round(u, 3)))
            depth.append((t, round(2 + 6 * max(0.0, u - 0.5), 2)))
            limit.append((t, 8.0))
        out.append(_lines(f"{prefix}_disk_utilization_ratio", {"instance": host}, util))
        out.append(_lines(f"{prefix}_disk_queue_depth", {"instance": host}, depth))
        out.append(_lines(f"{prefix}_disk_queue_limit", {"instance": host}, limit))
    return "".join(out)


def seasonal(metric: str, end_ms: int, step_ms: int = 300_000, days: int = 8) -> str:
    """A daily cycle over `days` days, a `boost` series x2.5 over the last 3 hours."""
    rng = random.Random(12345)
    normal, boost = [], []

    def load(t: int) -> float:
        hour = ((t - end_ms) % DAY_MS) / HOUR_MS
        daily = 1 + 2 * math.exp(-(((hour - 14) / 3.5) ** 2))
        return 100 * daily * math.exp(0.05 * rng.gauss(0, 1))

    for t in range(end_ms - days * DAY_MS, end_ms + 1, step_ms):
        normal.append((t, round(load(t), 3)))
        boost.append((t, round(load(t) * (2.5 if t > end_ms - 3 * HOUR_MS else 1), 3)))
    return _lines(metric, {"case": "normal"}, normal) + _lines(metric, {"case": "boost"}, boost)


def fleet(metric: str, start_ms: int, members: int = 40, steps: int = 300) -> str:
    """A fleet of pods with planted outliers (persistent 7, transient 23, drifting 31)."""
    rng = random.Random(42)
    out: list[str] = []
    for m in range(members):
        level = rng.gauss(0, 0.05)
        e = 0.0
        pts = []
        for t in range(steps):
            e = 0.6 * e + 0.08 * rng.gauss(0, 1)
            lv = level + e
            if m == 7:
                lv += 0.6
            if m == 23 and steps // 2 <= t < steps // 2 + 14:
                lv += 1.0
            if m == 31:
                lv += 0.8 * t / (steps - 1)
            pts.append(
                (
                    start_ms + t * 60_000,
                    round((50 + 20 * math.sin(2 * math.pi * t / steps)) * math.exp(lv), 4),
                )
            )
        out.append(_lines(metric, {"pod": f"api-{m:03d}", "job": "api"}, pts))
    return "".join(out)


def periodic(metric: str, end_ms: int, step_ms: int = 60_000, n: int = 720) -> str:
    """Two sines (period 1h and 10m) and small seeded noise: spectrum and filter ground truth."""
    rng = random.Random(5)
    start = end_ms - (n - 1) * step_ms
    pts = []
    for i in range(n):
        t = start + i * step_ms
        v = 10 + 3 * math.sin(2 * math.pi * t / HOUR_MS) + math.sin(2 * math.pi * t / 600_000)
        pts.append((t, round(v + rng.gauss(0, 0.2), 4)))
    return _lines(metric, {"job": "periodic"}, pts)


def spc(metric: str, end_ms: int) -> str:
    return spc_demo_text(metric, end_ms)


def replicas(end_ms: int, step_ms: int = 60_000, n: int = 120) -> str:
    """kube-state-metrics available replicas with no status_replicas beside it: the kubernetes
    pack's bound is missing, so charting it raises a context gap."""
    start = end_ms - (n - 1) * step_ms
    pts = [(start + i * step_ms, 3 if i % 40 else 2) for i in range(n)]
    return _lines(
        "kube_deployment_status_replicas_available",
        {"deployment": "web", "namespace": "shop"},
        pts,
    )


def outcome_histogram(prefix: str, end_ms: int, step_ms: int = 30_000, n: int = 240) -> str:
    """A latency histogram by outcome (`code` 200, 500, 404): failures are slower, and 404s are
    neither success nor failure (split_outcome leaves them out and says so)."""
    start = end_ms - (n - 1) * step_ms
    shares = {
        "200": (0.40, 0.70, 0.90, 0.97, 0.99, 0.998, 1.0),
        "500": (0.02, 0.05, 0.15, 0.40, 0.75, 0.95, 1.0),
        "404": (0.80, 0.95, 0.99, 1.0, 1.0, 1.0, 1.0),
    }
    rps = {"200": 30.0, "500": 1.5, "404": 2.0}
    out: list[str] = []
    for code, share in shares.items():
        cnt = 0.0
        buckets: dict[str, list] = {le: [] for le in LE}
        for i in range(n):
            t = start + i * step_ms
            cnt += rps[code] * (1 + 0.2 * math.sin(i / 20)) * step_ms / 1000
            for k, le in enumerate(LE):
                buckets[le].append((t, round(cnt * share[k], 1)))
        for le in LE:
            out.append(
                _lines(
                    f"{prefix}_rpc_duration_seconds_bucket",
                    {"service": "api", "code": code, "le": le},
                    buckets[le],
                )
            )
    return "".join(out)


#: (dag, task) pairs of the name-template family app_job_*_seconds: 24 distinct two-token slots
JOB_SLOTS = tuple(
    (dag, task)
    for dag in ("billing", "etl", "export", "ingest", "report", "sync")
    for task in ("load", "merge", "scan", "send")
)


def job_family(end_ms: int, step_ms: int = 60_000, n: int = 60) -> str:
    """`app_job_<dag>_<task>_seconds` gauges: names that encode a dimension, which source_learn
    collapses into the family app_job_*_seconds (catalog families.MIN_SUPPORT is 20)."""
    start = end_ms - (n - 1) * step_ms
    out: list[str] = []
    for j, (dag, task) in enumerate(JOB_SLOTS):
        pts = [(start + i * step_ms, round(5 + j + math.sin(i / 7 + j), 3)) for i in range(n)]
        out.append(_lines(f"app_job_{dag}_{task}_seconds", {"job": "batch"}, pts))
    return "".join(out)
