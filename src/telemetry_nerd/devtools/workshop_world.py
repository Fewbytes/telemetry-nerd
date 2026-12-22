"""The "Nerd Shop" world model for the DevOpsDays workshop lab (spec
docs/superpowers/specs/2026-11-16-devopsdays-workshop-lab-design.md, sections 3 and 4).

Everything is a pure function of (`WorldConfig`, time): `WorldModel.series` evaluates any set of
scrape slots, so the 14-day backfill and the live exporter agree exactly at every slot, including
the one at "now". Counters are cumulative sums of per-slot increments from `epoch_ms`, and the noise
of a slot is a hash of (seed, stream, slot), never sequential RNG state.

The planted lies (spec section 4) are `Schedule`s on the model; `WorldModel.truth` writes them out
as the ground truth (`truth.json`).

Little's law service: `checkout` (and every other pod) exports in-flight = lambda * W with 5% noise,
so L = lambda W holds, and the incident raises W (payment latency x3) while arrivals stay flat.
The M/G/c engine of `queue_sim` is not run here: it is a sequential simulation whose state at time t
needs every event since 0, which breaks the (seed, time) function the backfill relies on. Histogram
buckets and the in-flight gauge name are shared with it.
"""

from __future__ import annotations

import math
import zlib
from collections.abc import Iterator
from dataclasses import dataclass
from datetime import UTC, datetime
from statistics import NormalDist

import numpy as np

from telemetry_nerd.devtools.queue_sim import BUCKETS, METRIC_ACTIVE

SLOT_MS = 15_000  # the scrape interval; the world is defined on this grid
HOUR_MS = 3_600_000
DAY_MS = 24 * HOUR_MS
BACKFILL_DAYS = 14
TRUTH_HORIZON_DAYS = 7  # how far past the anchor truth.json lists periodic windows

LATENCY_SIGMA = 0.4  # lognormal shape of every latency distribution
SLOW_PATH_SHARE = 0.03  # lie 5: share of checkout requests on the slow path
SLOW_PATH_FACTOR = 10.0
SLOW_POD = "checkout-11"  # lie 4
SLOW_POD_FACTOR = 4.0
SLOW_POD_TRAFFIC_SHARE = 0.02
SPIKE_POD = "checkout-7"  # lie 1
SILENT_POD = "payment-3"  # lie 2
FLAKY_POD = "cart-2"  # lie 7: scrapes fail at random, so buckets arrive partly filled
FLAKY_SCRAPE_LOSS = 0.5
PAYMENT_BASE_MEDIAN_S = 0.08
INCIDENT_PAYMENT_FACTOR = 3.0
FRONTEND_ERROR_RATIO_BEFORE = 0.0020  # lie 3
FRONTEND_ERROR_RATIO_AFTER = 0.0021
FRONTEND_SHIFT_DAYS_BEFORE_ANCHOR = 3

METRIC_REQUESTS = "http_server_requests_total"
METRIC_DURATION = "http_server_request_duration_seconds"
METRIC_CPU = "container_cpu_usage_seconds_total"
METRIC_MEMORY = "container_memory_working_set_bytes"
METRIC_LIMITS = "kube_pod_container_resource_limits"
METRIC_UP = "up"
METRIC_BUILD = "nerdshop_build_info"

# The payment release (lab: compare latency before and after a deploy with a q-q plot): payment
# pods roll from RELEASE_FROM to RELEASE_TO one every RELEASE_POD_STEP_MS, starting
# RELEASE_AFTER_ANCHOR_MS after the anchor. The new version sends RELEASE_SLOW_SHARE of requests
# down a slow path (SLOW_PATH_FACTOR x): the median is unchanged, the tail is not.
RELEASE_SERVICE = "payment"
RELEASE_FROM = "v1.14.2"
RELEASE_TO = "v1.15.0"
RELEASE_AFTER_ANCHOR_MS = 2 * 24 * 3_600_000 + 13 * 3_600_000  # anchor + 2 days, 13:00 UTC
RELEASE_POD_STEP_MS = 120_000
RELEASE_SLOW_SHARE = 0.03
VERSIONS = {"frontend": "v3.2.0", "checkout": "v2.8.1", "payment": RELEASE_FROM, "cart": "v2.31.0"}
DEPLOY_INDEX = "nerdshop-deploys"


@dataclass(frozen=True)
class ServiceSpec:
    name: str
    pods: int
    route: str
    rps: float  # whole-service requests per second at the daily mean load
    median_s: float  # median latency of a request served by a healthy pod
    cpu_limit_cores: float
    memory_limit_bytes: float
    error_ratio: float


SERVICES = (
    ServiceSpec("frontend", 8, "/", 120.0, 0.05, 0.5, 512e6, FRONTEND_ERROR_RATIO_BEFORE),
    ServiceSpec("checkout", 12, "/checkout", 40.0, 0.10, 1.0, 1024e6, 0.001),
    ServiceSpec("payment", 6, "/pay", 40.0, PAYMENT_BASE_MEDIAN_S, 1.0, 768e6, 0.002),
    ServiceSpec("cart", 4, "/cart", 25.0, 0.03, 0.5, 256e6, 0.001),
)
SERVICE_BY_NAME = {s.name: s for s in SERVICES}


@dataclass(frozen=True)
class WorldConfig:
    seed: int
    anchor_ms: int  # go-live: UTC midnight; the backfill covers the BACKFILL_DAYS before it

    def __post_init__(self) -> None:
        if self.anchor_ms % DAY_MS:
            raise ValueError(
                f"anchor_ms must be UTC midnight (a multiple of {DAY_MS} ms) so the hourly "
                f"faults line up with wall-clock minutes, got {self.anchor_ms}"
            )

    @property
    def epoch_ms(self) -> int:
        return self.anchor_ms - BACKFILL_DAYS * DAY_MS


@dataclass(frozen=True)
class Schedule:
    """Windows [first_ms + k*period_ms, ... + duration_ms) for k = 0..repeats-1 (forever if None)."""

    first_ms: int
    period_ms: int
    duration_ms: int
    repeats: int | None = None

    def __post_init__(self) -> None:
        if self.duration_ms + SLOT_MS > self.period_ms:
            raise ValueError("a window plus one slot must fit in its period")

    def windows(self, start_ms: int, end_ms: int) -> list[dict[str, int]]:
        k = max(0, (start_ms - self.first_ms - self.duration_ms) // self.period_ms)
        out = []
        while (
            self.repeats is None or k < self.repeats
        ) and self.first_ms + k * self.period_ms < end_ms:
            w0 = self.first_ms + k * self.period_ms
            if w0 + self.duration_ms > start_ms:
                out.append({"start_ms": w0, "end_ms": w0 + self.duration_ms})
            k += 1
        return out

    def overlap_ms(self, slot_start_ms: np.ndarray) -> np.ndarray:
        """Milliseconds of each slot [s, s + SLOT_MS) covered by a window."""
        k0 = np.floor_divide(slot_start_ms - self.first_ms, self.period_ms)
        total = np.zeros(slot_start_ms.shape, dtype=np.int64)
        for k in (k0, k0 + 1):
            w0 = self.first_ms + k * self.period_ms
            lo = np.maximum(slot_start_ms, w0)
            hi = np.minimum(slot_start_ms + SLOT_MS, w0 + self.duration_ms)
            valid = k >= 0
            if self.repeats is not None:
                valid &= k < self.repeats
            total += np.where(valid, np.maximum(0, hi - lo), 0)
        return total

    def contains(self, t_ms: np.ndarray) -> np.ndarray:
        k = np.floor_divide(t_ms - self.first_ms, self.period_ms)
        inside = (t_ms - self.first_ms - k * self.period_ms < self.duration_ms) & (k >= 0)
        return inside if self.repeats is None else inside & (k < self.repeats)


@dataclass(frozen=True)
class Series:
    """One metric series over the sampled slots; `ts_ms` and `values` are parallel."""

    family: str  # the metric family the HELP/TYPE lines are for
    metric: str
    labels: dict[str, str]
    ts_ms: np.ndarray
    values: np.ndarray


def _uniform(seed: int, stream: str, keys: np.ndarray) -> np.ndarray:
    """Uniform [0,1) per integer key, a splitmix64 hash of (seed, stream, key)."""
    salt = ((zlib.crc32(stream.encode()) << 32) ^ seed) & 0xFFFFFFFFFFFFFFFF
    with np.errstate(over="ignore"):
        x = keys.astype(np.uint64) * np.uint64(0x9E3779B97F4A7C15) + np.uint64(salt)
        x = (x ^ (x >> np.uint64(30))) * np.uint64(0xBF58476D1CE4E5B9)
        x = (x ^ (x >> np.uint64(27))) * np.uint64(0x94D049BB133111EB)
        x = x ^ (x >> np.uint64(31))
    return (x >> np.uint64(11)).astype(np.float64) / float(1 << 53)


def _stochastic_round(x: np.ndarray, u: np.ndarray) -> np.ndarray:
    """Unbiased integer rounding: small expected counts (0.45 errors per slot) stay unbiased."""
    return np.floor(x + u).astype(np.int64)


def _load_factor(t_ms: np.ndarray) -> np.ndarray:
    """Diurnal (peak mid-afternoon UTC) times weekly (weekends at 70%) multiplier of mean load."""
    hours = (t_ms % DAY_MS) / HOUR_MS
    weekday = (t_ms // DAY_MS + 3) % 7  # 1970-01-01 was a Thursday; Monday = 0
    return (1 + 0.35 * np.sin(2 * math.pi * (hours - 9) / 24)) * np.where(weekday >= 5, 0.7, 1.0)


def iso_ms(t_ms: int) -> str:
    return (
        datetime.fromtimestamp(t_ms // 1000, UTC).strftime("%Y-%m-%dT%H:%M:%S")
        + f".{t_ms % 1000:03d}Z"
    )


_STD_NORMAL = NormalDist()


def _normal_cdf(x: float) -> float:
    return 0.5 * (1 + math.erf(x / math.sqrt(2)))


def _latency_cdf(le: float, median_s: float, slow_share: float) -> float:
    fast = _normal_cdf(math.log(le / median_s) / LATENCY_SIGMA)
    slow = _normal_cdf(math.log(le / (median_s * SLOW_PATH_FACTOR)) / LATENCY_SIGMA)
    return (1 - slow_share) * fast + slow_share * slow


def _mean_latency_s(median_s: np.ndarray, slow_share: float | np.ndarray) -> np.ndarray:
    mean_factor = math.exp(LATENCY_SIGMA**2 / 2)
    return median_s * mean_factor * (1 - slow_share + slow_share * SLOW_PATH_FACTOR)


def pod_names(service: ServiceSpec) -> list[str]:
    return [f"{service.name}-{i}" for i in range(service.pods)]


class WorldModel:
    def __init__(self, config: WorldConfig) -> None:
        self.config = config
        epoch = config.epoch_ms
        self.spike = Schedule(epoch + HOUR_MS + 5_000, 3 * HOUR_MS, 40_000)
        self.silent_once = Schedule(
            config.anchor_ms - DAY_MS + 14 * HOUR_MS + 3 * 60_000, 10**12, 38 * 60_000, repeats=1
        )
        self.silent_hourly = Schedule(epoch + 45 * 60_000, HOUR_MS, 10 * 60_000)
        self.flaky_scrapes = Schedule(epoch + 2 * HOUR_MS, 6 * HOUR_MS, 90 * 60_000)
        self.incident = Schedule(epoch + 20 * 60_000, HOUR_MS, 12 * 60_000)
        self.deploy_red_herring = Schedule(epoch + 18 * 60_000, HOUR_MS, 60_000)
        self.frontend_shift_ms = config.anchor_ms - FRONTEND_SHIFT_DAYS_BEFORE_ANCHOR * DAY_MS
        self.release_ms = config.anchor_ms + RELEASE_AFTER_ANCHOR_MS

    def release_at(self, pod: str) -> int | None:
        """When `pod` starts serving RELEASE_TO; None for pods the release does not touch."""
        service, _, i = pod.rpartition("-")
        if service != RELEASE_SERVICE:
            return None
        return self.release_ms + int(i) * RELEASE_POD_STEP_MS

    def _upgraded(self, pod: str, t_ms: np.ndarray) -> np.ndarray:
        at = self.release_at(pod)
        return np.zeros(t_ms.shape, dtype=bool) if at is None else t_ms >= at

    @property
    def first_slot(self) -> int:
        return self.config.epoch_ms // SLOT_MS

    def slot_at(self, t_ms: int) -> int:
        return t_ms // SLOT_MS

    def _pod_share(self, service: ServiceSpec, pod: str) -> float:
        if service.name != "checkout":
            return 1 / service.pods
        if pod == SLOW_POD:
            return SLOW_POD_TRAFFIC_SHARE
        return (1 - SLOW_POD_TRAFFIC_SHARE) / (service.pods - 1)

    def _median_s(self, service: ServiceSpec, pod: str, t_ms: np.ndarray) -> np.ndarray:
        incident = self.incident.contains(t_ms)
        payment = PAYMENT_BASE_MEDIAN_S * np.where(incident, INCIDENT_PAYMENT_FACTOR, 1.0)
        if service.name == "payment":
            return payment
        median = np.full(t_ms.shape, service.median_s)
        if service.name == "checkout":  # own work plus the downstream payment call
            median = median + payment
        if pod == SLOW_POD:
            median = median * SLOW_POD_FACTOR
        return median

    def _is_silent(self, pod: str, t_ms: np.ndarray) -> np.ndarray:
        if pod == FLAKY_POD:
            lost = _uniform(self.config.seed, f"{pod}:scrape", t_ms // SLOT_MS) < FLAKY_SCRAPE_LOSS
            return self.flaky_scrapes.contains(t_ms) & lost
        if pod != SILENT_POD:
            return np.zeros(t_ms.shape, dtype=bool)
        return self.silent_once.contains(t_ms) | self.silent_hourly.contains(t_ms)

    def _pod_state(self, service: ServiceSpec, pod: str, last_slot: int) -> dict[str, np.ndarray]:
        """Per-slot arrays for slots first_slot..last_slot (inclusive); cumulative where a counter."""
        seed = self.config.seed
        slots = np.arange(self.first_slot, last_slot + 1, dtype=np.int64)
        t_ms = slots * SLOT_MS
        u = {
            name: _uniform(seed, f"{pod}:{name}", slots)
            for name in ("req", "err", "gauge", "mem", "cpu")
        }
        lam = service.rps * self._pod_share(service, pod) * _load_factor(t_ms + SLOT_MS // 2)
        requests = _stochastic_round(
            lam * SLOT_MS / 1000 * (1 + 0.12 * (u["req"] - 0.5)), u["gauge"]
        )
        ratio = np.full(t_ms.shape, service.error_ratio)
        if service.name == "frontend":
            ratio = np.where(t_ms >= self.frontend_shift_ms, FRONTEND_ERROR_RATIO_AFTER, ratio)
        errors = _stochastic_round(requests * ratio, u["err"])

        upgraded = self._upgraded(pod, t_ms)
        slow_share = np.where(
            upgraded, RELEASE_SLOW_SHARE, SLOW_PATH_SHARE if service.name == "checkout" else 0.0
        )
        median = self._median_s(service, pod, t_ms)
        mean_latency = _mean_latency_s(median, slow_share)
        buckets = np.zeros((len(BUCKETS), len(slots)))
        for m, share in np.unique(np.stack([median, slow_share]), axis=1).T:
            at = (median == m) & (slow_share == share)
            for j, le in enumerate(BUCKETS):
                buckets[j, at] = requests[at] * _latency_cdf(le, float(m), float(share))

        cpu_frac = np.minimum(0.9, 0.2 * _load_factor(t_ms) * (1 + 0.2 * (u["cpu"] - 0.5)))
        cpu_seconds = cpu_frac * service.cpu_limit_cores * SLOT_MS / 1000
        if pod == SPIKE_POD:
            saturated_s = self.spike.overlap_ms(t_ms) / 1000
            cpu_seconds = cpu_seconds * (1 - saturated_s / (SLOT_MS / 1000)) + (
                service.cpu_limit_cores * saturated_s
            )
        memory_phase = (zlib.crc32(pod.encode()) % 360) * math.pi / 180
        memory = service.memory_limit_bytes * (
            0.45
            + 0.05 * np.sin(2 * math.pi * t_ms / (6 * HOUR_MS) + memory_phase)
            + 0.02 * u["mem"]
        )
        return {
            "t_ms": t_ms,
            "requests": requests,
            "errors": errors,
            "request_total": np.cumsum(requests),
            "error_total": np.cumsum(errors),
            "bucket_total": np.round(np.cumsum(buckets, axis=1)),
            "latency_sum": np.cumsum(requests * mean_latency),
            "in_flight": _stochastic_round(
                lam * mean_latency * (1 + 0.1 * (u["gauge"] - 0.5)), u["mem"]
            ),
            "cpu_total": np.cumsum(cpu_seconds),
            "memory": memory,
            "median": median,
            "slow_share": slow_share,
            "upgraded": upgraded,
            "error_ratio": ratio,
            "silent": self._is_silent(pod, t_ms),
        }

    def fault_slots(self, first_slot: int, last_slot: int, margin: int = 2) -> np.ndarray:
        """Slots within `margin` slots of a short fault window (lie 1's 40 s CPU saturation), in
        [first_slot, last_slot]. A coarse backfill adds these so the fault keeps full resolution."""
        out = []
        for w in self.spike.windows(first_slot * SLOT_MS, (last_slot + 1) * SLOT_MS):
            lo = w["start_ms"] // SLOT_MS - margin
            hi = (w["end_ms"] - 1) // SLOT_MS + margin
            out.append(np.arange(max(lo, first_slot), min(hi, last_slot) + 1))
        return np.unique(np.concatenate(out)) if out else np.empty(0, dtype=np.int64)

    def series(
        self,
        first_slot: int,
        last_slot: int,
        stride: int = 1,
        extra_slots: np.ndarray | None = None,
    ) -> Iterator[Series]:
        """Every series at slots first_slot, first_slot+stride, ... <= last_slot, plus
        `extra_slots` (e.g. fault_slots). A silent pod's exporter is dead: its metrics are absent
        at those slots and only `up` is 0."""
        if first_slot < self.first_slot:
            raise ValueError(f"slot {first_slot} is before the world starts at {self.first_slot}")
        at = np.arange(first_slot, last_slot + 1, stride)
        if extra_slots is not None and len(extra_slots):
            at = np.union1d(
                at, extra_slots[(extra_slots >= first_slot) & (extra_slots <= last_slot)]
            )
        at = at - self.first_slot
        for service in SERVICES:
            for pod in pod_names(service):
                state = self._pod_state(service, pod, last_slot)
                yield from self._pod_series(service, pod, state, at)

    def _pod_series(
        self, service: ServiceSpec, pod: str, state: dict[str, np.ndarray], at: np.ndarray
    ) -> Iterator[Series]:
        alive = ~state["silent"][at]
        ts = state["t_ms"][at]
        # Every series carries the identity `up` has, so the live scrape (honor_labels: true) and
        # the backfill write one label set and a pod is a single series across the seam.
        target = {"job": service.name, "instance": pod}
        pod_labels = {**target, "service": service.name, "pod": pod}
        container = {**target, "pod": pod, "container": service.name}

        def emit(family, metric, labels, values):
            return Series(
                family, metric, labels, ts[alive], np.asarray(values, dtype=np.float64)[alive]
            )

        yield Series(
            METRIC_UP,
            METRIC_UP,
            target,
            ts,
            alive.astype(np.float64),
        )
        for code, total in (("200", state["request_total"] - state["error_total"]),
                            ("500", state["error_total"])):  # fmt: skip
            yield emit(METRIC_REQUESTS, METRIC_REQUESTS,
                       {**pod_labels, "route": service.route, "code": code}, total[at])  # fmt: skip
        route_labels = {**pod_labels, "route": service.route}
        for j, le in enumerate(BUCKETS):
            yield emit(METRIC_DURATION, f"{METRIC_DURATION}_bucket",
                       {**route_labels, "le": f"{le:g}"}, state["bucket_total"][j][at])  # fmt: skip
        yield emit(METRIC_DURATION, f"{METRIC_DURATION}_bucket",
                   {**route_labels, "le": "+Inf"}, state["request_total"][at])  # fmt: skip
        yield emit(
            METRIC_DURATION, f"{METRIC_DURATION}_sum", route_labels, state["latency_sum"][at]
        )
        yield emit(
            METRIC_DURATION, f"{METRIC_DURATION}_count", route_labels, state["request_total"][at]
        )
        yield emit(METRIC_ACTIVE, METRIC_ACTIVE, pod_labels, state["in_flight"][at])
        upgraded = state["upgraded"][at]
        for version, on in ((VERSIONS[service.name], ~upgraded), (RELEASE_TO, upgraded)):
            if on.any():
                live = alive & on
                yield Series(METRIC_BUILD, METRIC_BUILD, {**pod_labels, "version": version},
                             ts[live], np.ones(int(live.sum())))  # fmt: skip
        yield emit(METRIC_CPU, METRIC_CPU, container, state["cpu_total"][at])
        yield emit(METRIC_MEMORY, METRIC_MEMORY, container, state["memory"][at])
        for resource, limit in (
            ("cpu", service.cpu_limit_cores),
            ("memory", service.memory_limit_bytes),
        ):
            yield emit(METRIC_LIMITS, METRIC_LIMITS, {**container, "resource": resource},
                       np.full(len(at), limit))  # fmt: skip

    def access_log_docs(
        self, first_slot: int, last_slot: int, sample_rate: float
    ) -> Iterator[dict]:
        """One document per sampled request (about `sample_rate` of them), shaped for the ES index
        `nerdshop-access-*`. `_id` is deterministic, so re-ingesting a range is idempotent. A
        silent pod logs nothing."""
        seed = self.config.seed
        window = slice(first_slot - self.first_slot, None)
        for service in SERVICES:
            for pod in pod_names(service):
                state = {k: v[window] for k, v in self._pod_state(service, pod, last_slot).items()}
                slots = state["t_ms"] // SLOT_MS
                n = _stochastic_round(
                    state["requests"] * sample_rate, _uniform(seed, f"{pod}:logn", slots)
                )
                n = np.where(state["silent"], 0, n)
                doc_slot = np.repeat(np.arange(len(slots)), n)
                doc_no = np.arange(n.sum()) - np.repeat(np.cumsum(n) - n, n)
                key = slots[doc_slot] * 4096 + doc_no
                z = np.array(
                    [_STD_NORMAL.inv_cdf(max(u, 1e-12)) for u in _uniform(seed, f"{pod}:logd", key)]
                )
                slow = _uniform(seed, f"{pod}:logs", key) < state["slow_share"][doc_slot]
                duration_s = (
                    state["median"][doc_slot]
                    * np.where(slow, SLOW_PATH_FACTOR, 1.0)
                    * np.exp(LATENCY_SIGMA * z)
                )
                start_ms = state["t_ms"][doc_slot] + (
                    _uniform(seed, f"{pod}:logt", key) * SLOT_MS
                ).astype(np.int64)
                failed = _uniform(seed, f"{pod}:loge", key) < state["error_ratio"][doc_slot]
                for i in range(len(key)):
                    end_ms = start_ms[i] + int(duration_s[i] * 1000)
                    yield {
                        "_id": f"{pod}-{slots[doc_slot[i]]}-{doc_no[i]}",
                        "@timestamp": iso_ms(int(start_ms[i])),
                        "service": service.name,
                        "pod": pod,
                        "route": service.route,
                        "status": 500 if failed[i] else 200,
                        "duration_ms": round(float(duration_s[i]) * 1000, 3),
                        "start": iso_ms(int(start_ms[i])),
                        "end": iso_ms(int(end_ms)),
                        "in_flight": int(state["in_flight"][doc_slot[i]]),
                        "version": (
                            RELEASE_TO if state["upgraded"][doc_slot[i]] else VERSIONS[service.name]
                        ),
                    }

    def deploy_events(self, start_ms: int, end_ms: int) -> Iterator[dict]:
        """The payment release as deploy-log documents in [start_ms, end_ms): one per pod as it
        switches, for the index DEPLOY_INDEX (Kibana and Grafana draw them as markers)."""
        for pod in pod_names(SERVICE_BY_NAME[RELEASE_SERVICE]):
            at = self.release_at(pod)
            if at is not None and start_ms <= at < end_ms:
                yield {
                    "_id": f"deploy-{pod}-{RELEASE_TO}",
                    "_index": DEPLOY_INDEX,
                    "@timestamp": iso_ms(at),
                    "event": "deployment",
                    "service": RELEASE_SERVICE,
                    "pod": pod,
                    "version": RELEASE_TO,
                    "previous_version": RELEASE_FROM,
                    "message": f"rolling update {RELEASE_SERVICE} {RELEASE_FROM} -> {RELEASE_TO}: "
                    f"{pod} ready",
                }

    def truth(self) -> dict:
        cfg = self.config
        end = cfg.anchor_ms + TRUTH_HORIZON_DAYS * DAY_MS

        def windows(*schedules: Schedule) -> list[dict[str, int]]:
            return sorted(
                (w for s in schedules for w in s.windows(cfg.epoch_ms, end)),
                key=lambda w: w["start_ms"],
            )

        return {
            "seed": cfg.seed,
            "anchor_ms": cfg.anchor_ms,
            "epoch_ms": cfg.epoch_ms,
            "slot_ms": SLOT_MS,
            "services": {s.name: pod_names(s) for s in SERVICES},
            "lies": {
                "1": {"name": "mean rollup erases a spike", "pod": SPIKE_POD,
                      "metric": METRIC_CPU, "saturates_to": "limit",
                      "windows": windows(self.spike)},
                "2": {"name": "dead pod disappears from the average", "pod": SILENT_POD,
                      "metric": METRIC_UP, "windows": windows(self.silent_once, self.silent_hourly)},
                "3": {"name": "autoscaled axis", "service": "frontend",
                      "metric": METRIC_REQUESTS, "error_ratio_before": FRONTEND_ERROR_RATIO_BEFORE,
                      "error_ratio_after": FRONTEND_ERROR_RATIO_AFTER,
                      "shift_ms": self.frontend_shift_ms},
                "4": {"name": "p99 of p99s", "pod": SLOW_POD, "metric": METRIC_DURATION,
                      "latency_factor": SLOW_POD_FACTOR, "traffic_share": SLOW_POD_TRAFFIC_SHARE},
                "5": {"name": "average hides the tail", "service": "checkout",
                      "slow_path_share": SLOW_PATH_SHARE, "slow_path_factor": SLOW_PATH_FACTOR,
                      "index": "nerdshop-access-*"},
                "7": {"name": "missing samples leave partial buckets", "pod": FLAKY_POD,
                      "metric": METRIC_UP, "scrape_loss": FLAKY_SCRAPE_LOSS,
                      "windows": windows(self.flaky_scrapes)},
                "6": {"name": "the incident", "service": "payment", "latency_factor": INCIDENT_PAYMENT_FACTOR,
                      "effect": f"{METRIC_ACTIVE} of checkout rises, arrivals flat, L = lambda W",
                      "windows": windows(self.incident),
                      "red_herring": {"what": "cart deploy annotation",
                                      "windows": windows(self.deploy_red_herring)}},
                "8": {"name": "a release degrades the tail, not the median",
                      "service": RELEASE_SERVICE, "from": RELEASE_FROM, "to": RELEASE_TO,
                      "metric": METRIC_DURATION, "slow_path_share": RELEASE_SLOW_SHARE,
                      "slow_path_factor": SLOW_PATH_FACTOR, "deploy_index": DEPLOY_INDEX,
                      "build_info": METRIC_BUILD,
                      "pods": {p: self.release_at(p)
                               for p in pod_names(SERVICE_BY_NAME[RELEASE_SERVICE])}},
            },
        }  # fmt: skip
