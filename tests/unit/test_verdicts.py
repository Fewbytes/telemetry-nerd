"""Binding verdicts (bead czt.4): per-signal health against reference windows, with evidence."""

import json
import math
from statistics import NormalDist

import numpy as np
import polars as pl
import pytest
from mcp import Client

from telemetry_nerd.analysis import verdicts
from telemetry_nerd.analysis.histogram import from_matrix, histogram_expr
from telemetry_nerd.analysis.seasonal_dist import Hist
from telemetry_nerd.analysis.spc import cusum_arl
from telemetry_nerd.analysis.stats import chi2_isf, chi2_sf
from telemetry_nerd.analysis.verdicts import (
    CUSUM_K,
    CountNull,
    Onset,
    RoleResult,
    cusum_h,
    episodes,
    family,
    judge_counts,
    judge_roles,
    judge_values,
    near_bound,
    order_onsets,
    share_threshold,
)
from telemetry_nerd.core.summary import ABSENCE_ADVICE
from telemetry_nerd.mcp.server import build_mcp
from telemetry_nerd.model.discovery import Discovery
from telemetry_nerd.model.discovery import MetricInfo as DiscoveredMetric
from telemetry_nerd.model.series import (
    BUCKET_SCHEMA,
    SERIES_SCHEMA,
    FetchResult,
    labels_json,
    series_id,
)

from .fakes import NOW, FakeSource, make_service
from .verdict_sim import (
    SPARSE_1H,
    SPARSE_3H,
    SPARSE_3H_CLUSTERED,
    SPARSE_3H_VARYING,
    STEP_MS,
    Gauge,
    Scenario,
    cycles,
    gauge_cycles,
    gauge_inputs,
    red_inputs,
    ts,
    use_inputs,
)

T = ts()
MIN = 60_000


def _min(ms):  # minutes since now's window start
    return (ms - (T[0] - STEP_MS)) / STEP_MS


# --- the statistics (pure) ------------------------------------------------------------------------
def test_family_cusum_episodes_onsets_near_bound_and_threshold():
    f = family(0.05, 3)
    assert (f.per_role, f.per_detector) == (pytest.approx(0.05 / 3), pytest.approx(0.05 / 6))
    h = cusum_h(60, 0.01)
    assert 60 / cusum_arl(CUSUM_K, h) <= -math.log1p(-0.01) * 1.01
    assert cusum_h(60, 0.001) > h and cusum_h(600, 0.01) > h  # stricter / longer -> higher
    z = np.zeros(60)
    z[20:28] = 4.0
    (e,) = episodes(z, 5.0)
    assert (e.side, e.start, e.signal, e.end) == (1, 20, 21, 27)
    z2 = np.zeros(60)
    z2[50:] = 4.0
    (e2,) = episodes(z2, 5.0)
    assert e2.start == 50 and e2.end is None
    a = Onset(10 * MIN, 7 * MIN, 11 * MIN, "cusum")
    b = Onset(20 * MIN, 17 * MIN, 21 * MIN, "cusum")
    c = Onset(12 * MIN, 9 * MIN, 13 * MIN, "cusum")
    o = order_onsets({"errors": b, "duration": a})
    assert o.first == "duration" and o.clusters == [["duration"], ["errors"]]
    o2 = order_onsets({"errors": c, "duration": a})
    assert o2.first is None and o2.clusters == [["duration", "errors"]]
    before = Onset(None, None, 0, "before_window")
    assert order_onsets({"rate": before, "errors": b}).first == "rate"
    y = np.array([0.5, 0.95, 0.96, 0.97, 0.5, 0.95, 0.5])
    nb = near_bound(y, 1.0)
    assert nb.steps == 4 and nb.runs == [(1, 3)]
    lo, hi = np.array([0, 0.1, 0.25, 0.5]), np.array([0.1, 0.25, 0.5, math.inf])
    refs = [Hist(j, 0, 1, lo, hi, np.array([700.0, 250, 40, 10])) for j in (1, 2, 3)]
    x, enough = share_threshold(refs, np.array([0.1, 0.25, 0.5]))
    assert x == 0.25 and enough  # 5% above 0.25 (50 per window)


def test_no_events_is_no_change_and_few_references_insufficient():
    zero = (np.zeros(60), np.full(60, 3000.0))
    j = judge_counts(zero, [zero] * 4, T, STEP_MS, alpha_level=0.01, alpha_episode=0.01)
    assert j.status == "no_change" and j.now_value == 0.0
    cs = cycles(1)
    j = judge_values(cs[0].rate, [c.rate for c in cs[1:3]], T, STEP_MS, alpha_level=0.01,
                     alpha_episode=0.01)  # fmt: skip
    assert j.status == "insufficient" and "reference windows" in j.reasons[0]


@pytest.mark.calibration
@pytest.mark.parametrize(("kind", "inputs"), [("RED", red_inputs), ("USE", use_inputs)])
def test_quiet_bindings_raise_no_flag_at_the_family_alpha(kind, inputs):
    n = 150
    flagged = sum(
        any(r.judgement.status == "changed" for r in judge_roles(inputs(cycles(s)), T, STEP_MS)[0].values())
        for s in range(n)
    )  # fmt: skip
    # family-wise 5%; calibrated 1-1.5% (scripts/calibrate_verdicts.py): binomial 99% upper bound
    assert flagged / n <= 0.05 + 2.6 * math.sqrt(0.05 * 0.95 / n)


def test_an_error_burst_is_flagged_on_errors_as_a_burst_with_its_onset():
    for s in range(1):
        res, _, order = judge_roles(
            red_inputs(cycles(s, Scenario(error_burst=(30, 37)))), T, STEP_MS
        )
        j = res["errors"].judgement
        assert j.status == "changed" and j.direction == "higher"
        assert j.pattern in ("burst", "sustained"), j.pattern
        assert _min(j.onset.lo_ms) <= 30 <= _min(j.onset.hi_ms)
        assert res["rate"].judgement.status != "changed" or s in ()
        assert order.order[0] == "errors" or res["duration"].judgement.status == "changed"


@pytest.mark.calibration
def test_latency_first_then_errors_is_ordered():
    right = covered = 0
    for s in range(12):
        sc = Scenario(latency_shift=20, error_burst=(40, 47))
        res, _, order = judge_roles(red_inputs(cycles(s, sc)), T, STEP_MS)
        d, e = res["duration"].judgement, res["errors"].judgement
        assert d.status == e.status == "changed" and d.direction == "higher"
        covered += _min(d.onset.lo_ms) <= 20 <= _min(d.onset.hi_ms)  # ~95% intervals
        assert order.first in ("duration", None)  # never errors first
        right += order.first == "duration"
    assert right >= 11 and covered >= 10


def test_a_saturation_episode_flags_utilization_and_saturation_near_the_bound():
    for s in range(1):
        res, _, order = judge_roles(
            use_inputs(cycles(s, Scenario(saturation=(20, 40)))), T, STEP_MS
        )
        u, q = res["utilization"], res["saturation"]
        assert u.judgement.status == q.judgement.status == "changed"
        assert u.judgement.direction == q.judgement.direction == "higher"
        assert u.near[""].runs and u.near[""].runs[0][0] == 20
        # onsets 2 min apart, intervals overlap: not ordered
        assert order.first in (None, "utilization")


# --- a recurring step at the same phase of every window (vyi2) ----------------------------------
def test_chi_square_tail_and_quantile_match_the_tables():
    assert chi2_isf(0.05, 4) == pytest.approx(9.4877, abs=1e-3)
    assert chi2_isf(0.01, 3) == pytest.approx(11.3449, abs=1e-3)
    assert chi2_isf(0.05, 1) == pytest.approx(3.8415, abs=1e-3)
    assert chi2_sf(chi2_isf(1e-5, 5), 5) == pytest.approx(1e-5, rel=1e-6)


def _rate(sc, null, s=0):
    return judge_roles({"rate": red_inputs(cycles(s, sc, null=null))["rate"]}, T, STEP_MS)[0][
        "rate"
    ].judgement


def test_a_step_at_the_same_phase_of_every_window_is_the_reference_shape_not_a_change():
    """vyi2 (from zmx8): every window's level jitter redrawn at minute 20 (a batch whose size
    varies). Seed 34: now's rate step outranked the 4 reference steps and was flagged; the step
    is now found in the reference windows and folded into every window's two levels."""
    sc = Scenario(jitter_step=20)
    j = _rate(sc, sc, 34)
    assert j.status == "no_change"
    assert j.stage.step.at == 20 and "recurring_step" in j.caveats
    assert not j.step_level.flagged
    # no step in the reference windows: none folded, now's own step is still a shift
    j = _rate(Scenario(fixed_step=20, step_factor=1.3), None)
    assert j.stage.step is None and j.status == "changed" and j.pattern == "shift"


def test_a_recurring_step_that_changed_size_phase_or_stopped_is_flagged():
    cron = Scenario(fixed_step=20, step_factor=1.3)
    assert _rate(cron, cron).status == "no_change"
    # bigger: now's step against the reference windows' steps, onset at the phase
    j = _rate(Scenario(fixed_step=20, step_factor=1.6), cron)
    assert j.status == "changed" and (j.pattern, j.direction) == ("shift", "higher")
    assert j.onset.basis == "recurring_step" and j.step_level.flagged
    assert _min(j.onset.lo_ms) <= 20 <= _min(j.onset.hi_ms)
    from types import SimpleNamespace

    from telemetry_nerd.core.binding_view import RolePlan
    from telemetry_nerd.core.verdict_ops import VerdictOps, _Role

    ds = SimpleNamespace(record_statistics=lambda _: None, meta=lambda _: None)
    ops = VerdictOps(SimpleNamespace(datasets=ds))  # type: ignore[arg-type]
    plan = RolePlan("rate", "http_server_requests_total", "rate", "rate(x[1m])")
    d = ops._wire("rate", _Role(plan), RoleResult(j, 0.0083, 0.0083), 4, T, STEP_MS)
    rs = d["recurring_step"]
    assert rs["flagged"] and rs["now"] > max(rs["reference"]) and len(rs["reference"]) == 4
    assert rs["at"] == d["onset"]["at"] and "recurring_step" in d["caveats"]
    assert d["onset"]["basis"] == "recurring_step" and d["pattern"] == "shift"
    # stopped
    j = _rate(Scenario(), cron)
    assert j.status == "changed" and j.direction == "lower" and j.step_level.flagged
    # moved to minute 40: an episode between the two phases
    j = _rate(Scenario(fixed_step=40, step_factor=1.3), cron)
    assert j.status == "changed" and j.episodes and j.pattern == "burst"
    assert 18 <= _min(j.onset.at_ms) <= 22 and j.direction == "lower"


def _flag_rate(sc, null, role, n):
    return sum(
        judge_roles(red_inputs(cycles(s, sc, null=null)), T, STEP_MS)[0][role].judgement.status
        == "changed"
        for s in range(n)
    )


@pytest.mark.calibration
def test_a_recurring_step_of_varying_size_raises_flags_at_most_at_the_family_alpha():
    """vyi2: the level jitter redrawn at minute 20 of every window (now and the 4 reference
    windows). Before the fold: 20/200 flagged (10%; rate 16/200, about 1/(k+1) of the seeds
    whose reference steps exceed the theoretical h); after: 11/200 (rate 8)."""
    sc, n = Scenario(jitter_step=20), 200
    flagged = sum(
        any(r.judgement.status == "changed" for r in judge_roles(
            red_inputs(cycles(s, sc, null=sc)), T, STEP_MS)[0].values())
        for s in range(n)
    )  # fmt: skip
    assert flagged / n <= 0.05 + 2.6 * math.sqrt(0.05 * 0.95 / n)


@pytest.mark.calibration
def test_a_recurring_step_keeps_its_power_for_a_changed_size_or_phase_or_a_new_step():
    """Rate role, 4 reference windows with a fixed x1.3 step at minute 20, 100 seeds. Before
    the fold (n = 200): size x1.6 36/200, phase 40 2/200, a x1.3 step only now 200/200; after:
    178/200, 200/200, 200/200."""
    cron, n = Scenario(fixed_step=20, step_factor=1.3), 100
    assert _flag_rate(Scenario(fixed_step=20, step_factor=1.6), cron, "rate", n) >= 0.75 * n
    assert _flag_rate(Scenario(fixed_step=40, step_factor=1.3), cron, "rate", n) >= 0.95 * n
    assert _flag_rate(cron, None, "rate", n) >= 0.95 * n


# --- through the service -------------------------------------------------------------------------
METRICS = (
    ("http_server_requests_total", "counter"),
    ("http_server_request_duration_seconds", "histogram"),
    ("http_server_active_requests", "gauge"),
    ("node_cpu_seconds_total", "counter"),
    ("node_pressure_cpu_waiting_seconds_total", "counter"),
)
LES = [0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, math.inf]
W0 = NOW - 3_600_000  # now's window: the last hour
_N = NormalDist()


def _at(minute: float) -> int:
    return int(W0 + minute * MIN)


# (seed, minute or hour, member, salt), method, args -> that draw. A source asks for the same draw
# many times (overlapping windows, hourly keys, `_req` under errors and durations, sources with the
# same seed): a generator per ask was most of this module's time
_DRAWS: dict = {}


class _FirstDraw:
    """The first draw of `np.random.default_rng(key)`, memoised: the same values as a fresh
    generator, built once per (key, method, args)."""

    __slots__ = ("key",)

    def __init__(self, key):
        self.key = key

    def __getattr__(self, method):
        def draw(*args):
            k = (
                self.key,
                method,
                tuple(tuple(a) if isinstance(a, np.ndarray) else a for a in args),
            )
            v = _DRAWS.get(k)
            if v is None:
                v = _DRAWS[k] = getattr(np.random.default_rng(list(self.key)), method)(*args)
            return v

        return draw


class ScenarioSource(FakeSource):
    """Seeded values keyed by (minute, member): any window is reproducible. Per-window level
    jitter (windows end at NOW - k h), per-minute noise; scenario changes at absolute times
    inside now's window."""

    def __init__(
        self,
        seed=0,
        error_burst=None,
        latency_shift=None,
        saturation=None,
        members=2,
        errorless=(),
        born=None,
        p99_gauge=False,
    ):
        metrics = (*METRICS, ("http_server_p99_seconds", "gauge")) if p99_gauge else METRICS
        ms = tuple(DiscoveredMetric(n, t, None, None) for n, t in metrics)
        hist = {n: "classic" for n, t in METRICS if t == "histogram"}
        super().__init__(
            name="default", n_series=members,
            discovery=Discovery(ms, ("service_name", "instance"), hist, None, 1.0, (), False),
        )  # fmt: skip
        self.seed, self.members = seed, members
        self.burst, self.shift, self.sat = error_burst, latency_shift, saturation
        # members that never had an error: no error series (born on the first error, like
        # span-metrics STATUS_CODE_ERROR or a {code="500"} child)
        self.errorless = errorless
        # member -> minute: its error series is born at that minute of now's window (lep)
        self.born = born or {}
        self.exprs: list[str] = []

    def _rng(self, t: int, m: int, salt: int, hourly=False):
        # hourly: one level per hour-long window (NOW - k h, NOW - (k-1) h], as verdict_sim's
        # per-cycle jitter. Keyed on clock hours (t // 1 h) instead, every window held a level
        # step at NOW's minute past the hour (40): a real change at minute 20 of each window,
        # a false alarm on ~25% of seeds (bead zmx8). + 10^6: SeedSequence keys are >= 0
        key = (t - NOW - 1) // 3_600_000 + 1_000_000 if hourly else t // MIN
        return _FirstDraw((self.seed, key, m, salt))

    def _in(self, span, t):
        return span is not None and _at(span[0]) < t <= _at(span[1])

    def _req(self, t, m):
        lam = 50 * math.exp(self._rng(t, m, 1, True).normal(0, 0.05))
        return float(
            self._rng(t, m, 2).poisson(lam * 60 * math.exp(self._rng(t, m, 3).normal(0, 0.03)))
        )

    def _value(self, expr, t, m):
        if "5.." in expr:
            p = 0.002 * math.exp(
                self._rng(t, m, 4, True).normal(0, 0.1) + self._rng(t, m, 5).normal(0, 0.2)
            )
            if self._in(self.burst, t):
                p *= 10
            return float(self._rng(t, m, 6).binomial(int(self._req(t, m)), min(p, 1))) / 60
        if "requests_total" in expr:
            return self._req(t, m) / 60
        if "idle" in expr:
            if self._in(self.sat, t):
                return 0.97 + self._rng(t, m, 7).normal(0, 0.01)
            return (
                0.4 + self._rng(t, m, 8, True).normal(0, 0.03) + self._rng(t, m, 9).normal(0, 0.03)
            )
        if "pressure" in expr:
            q = 0.05 * math.exp(
                self._rng(t, m, 10, True).normal(0, 0.1) + self._rng(t, m, 11).normal(0, 0.15)
            )
            return q * (5 if self._in(self.sat, t) else 1)
        if "p99_seconds" in expr:
            # a little noise: a constant reference has no noise to judge a change by (09qv.4)
            noise = math.exp(self._rng(t, m, 13).normal(0, 0.03))
            return 0.3 * noise * (1.6 if self.shift is not None and t > _at(self.shift) else 1.0)
        if "active_requests" in expr:
            return 7 + self._rng(t, m, 12).normal(0, 0.5)
        return 1.0

    async def fetch(self, expr, rng, step_ms):
        self.calls += 1
        self.exprs.append(expr)
        label = "instance" if "node_" in expr else "service_name"
        tss = list(range(rng.start_ms, rng.end_ms + 1, step_ms))
        ms = [m for m in range(self.members) if not ("5.." in expr and m in self.errorless)]
        labels = [{label: f"s{k}"} for k in ms]
        sids = [series_id(self.name, lb) for lb in labels]
        rows = [
            (t, sids[i], self._value(expr, t, m))
            for i, m in enumerate(ms)
            for t in tss
            if not ("5.." in expr and m in self.born and t <= _at(self.born[m]))
        ]
        buckets = pl.DataFrame(
            {"ts_ms": [r[0] for r in rows], "series_id": [r[1] for r in rows],
             "avg": [r[2] for r in rows], "min": [r[2] for r in rows], "max": [r[2] for r in rows],
             "count": [4] * len(rows)},
            schema=BUCKET_SCHEMA,
        )  # fmt: skip
        series = pl.DataFrame(
            {"series_id": sids, "labels": [labels_json(lb) for lb in labels]}, schema=SERIES_SCHEMA
        )
        return FetchResult(buckets, series)

    async def fetch_histogram(self, selector, by, rng, step_ms):
        self.calls += 1
        self.hist_selectors.append(selector)
        tss = range(rng.start_ms, rng.end_ms + 1, step_ms)
        groups = list(range(self.members)) if by else [None]
        result = []
        for g in groups:
            ms = range(self.members) if g is None else [g]
            per_t = {}
            for t in tss:
                cum = np.zeros(len(LES))
                for m in ms:
                    med = 0.08 * math.exp(
                        self._rng(t, m, 13, True).normal(0, 0.03)
                        + self._rng(t, m, 14).normal(0, 0.04)
                    )
                    if self.shift is not None and t > _at(self.shift):
                        med *= 1.6
                    cdf = [
                        _N.cdf(math.log(le / med) / 0.5) if math.isfinite(le) else 1.0 for le in LES
                    ]
                    probs = np.diff(np.r_[0.0, cdf])
                    cum += np.cumsum(self._rng(t, m, 15).multinomial(int(self._req(t, m)), probs))
                per_t[t] = cum
            lab = {} if g is None else {"service_name": f"s{g}"}
            for i, le in enumerate(LES):
                result.append({
                    "metric": {**lab, "le": "+Inf" if not math.isfinite(le) else f"{le:g}"},
                    "values": [[t / 1000, str(per_t[t][i])] for t in tss],
                })  # fmt: skip
        return from_matrix(self.name, result, expr=histogram_expr(selector, by, step_ms))


async def _svc(tmp_path, **kw):
    svc = make_service(tmp_path, ScenarioSource(**kw))
    await svc.learn("default")
    return svc


RANGE = {"start": "now-1h", "end": "now", "step": "1m"}


async def test_red_verdict_orders_a_latency_shift_before_an_error_burst(tmp_path):
    svc = await _svc(tmp_path, seed=3, latency_shift=20, error_burst=(40, 47))
    out = await svc.binding_verdict(
        source="default", suggestion="RED:otel_http", reference="previous", **RANGE
    )
    roles = out["roles"]
    assert roles["duration"]["status"] == roles["errors"]["status"] == "changed"
    assert roles["rate"]["status"] == "no_change"
    assert roles["duration"]["direction"] == "higher" and roles["errors"]["pattern"] == "burst"
    assert out["summary"]["first"] == "duration"
    assert out["summary"]["moved"][:2] == ["duration", "errors"]
    assert out["summary"]["text"].startswith("First duration higher")
    assert out["reference"]["scheme"] == "previous" and len(out["reference"]["windows"]) == 4
    assert out["family"]["roles_judged"] == 3 and out["family"]["per_detector"] == pytest.approx(
        0.05 / 6, rel=1e-3
    )
    # latency: a threshold from the reference histograms, never a percentile
    th = roles["duration"]["threshold"]
    assert th["x"] == 0.25 and th["now_share"] > th["reference_share"]
    src = svc.sources.get("default")
    assert src.hist_selectors and not any("quantile" in e for e in src.exprs)
    # evidence: statistics citing the role datasets, unflagged over clean source data
    ev = {e["name"]: e for e in roles["errors"]["evidence"]}
    assert {"errors_odds_ratio_vs_reference", "errors_share_now", "errors_onset_ms"} <= set(ev)
    assert ev["errors_odds_ratio_vs_reference"]["dataset"] == roles["errors"]["dataset"]
    on = ev["errors_onset_ms"]
    assert on["interval"][0] <= _at(40) <= on["interval"][1]
    assert all(
        "input_uncertainty" not in e["params"]
        for r in roles.values()
        for e in r.get("evidence", [])
    )
    assert "input_uncertainty_unknown" not in out["caveats"]
    # spec §5.4: moved roles are special causes, the unchanged one sits in the envelope
    assert roles["duration"]["source"] == roles["errors"]["source"] == "special_cause"
    assert roles["rate"]["source"] == "common_cause"
    assert ev["errors_odds_ratio_vs_reference"]["source"] == "special_cause"
    assert ev["errors_onset_ms"]["source"] == "special_cause"
    assert "source" not in ev["errors_share_now"]  # a level, not a variation
    assert "special cause" in out["summary"]["text"]
    assert {(v["role"], v["source"]) for v in out["variation"]} >= {
        ("duration", "special_cause"), ("errors", "special_cause"), ("rate", "common_cause"),
    }  # fmt: skip


async def test_quiet_red_verdict_flags_nothing_reference_schemes_and_no_series(tmp_path):
    svc = await _svc(tmp_path, seed=5)
    out = await svc.binding_verdict(
        source="default", suggestion="RED:otel_http", reference="previous", **RANGE
    )
    assert {r["status"] for r in out["roles"].values()} == {"no_change"}
    assert out["summary"]["moved"] == [] and out["summary"]["text"].startswith("No golden signal")
    assert {v["source"] for v in out["variation"]} == {"common_cause"}
    # reference schemes: a profile needs a seasonal profile; a day takes seven days
    with pytest.raises(ValueError, match="operating_profile"):
        await svc.binding_verdict(
            source="default", suggestion="RED:otel_http", reference="profile", **RANGE
        )
    short = {"start": "now-1h", "end": "now", "step": "20m"}  # the windows, not the judgement
    out = await svc.binding_verdict(
        source="default", suggestion="RED:otel_http", reference="day", **short
    )
    assert out["reference"]["scheme"] == "1d" and len(out["reference"]["windows"]) == 7
    from telemetry_nerd.model.time import iso

    assert out["reference"]["windows"][0][1] == iso(NOW - 86_400_000)  # a day before now's end
    with pytest.raises(ValueError, match="reference"):
        await svc.binding_verdict(
            source="default", suggestion="RED:otel_http", reference="nope", **RANGE
        )
    # a role with no series says absence of evidence, not no change
    (tmp_path / "empty").mkdir()
    svc = await _svc(tmp_path / "empty", members=0)
    out = await svc.binding_verdict(
        source="default", suggestion="RED:otel_http", reference="previous", **RANGE
    )
    notes = [r["empty_result"] for r in out["roles"].values() if "empty_result" in r]
    assert notes and all(ABSENCE_ADVICE in n for n in notes), out["roles"]


async def test_error_series_born_absent_or_partial_and_the_mcp_tool(tmp_path, monkeypatch):
    """lep: the error series of s0 is born at minute 20 of now's window. Its 20 earlier steps
    count 0 errors where requests report (as analyze reads them), not gaps lost from both sides:
    the same burst is judged as with the series present throughout, disclosed as absent_as_zero."""
    (tmp_path / "born").mkdir()
    (tmp_path / "full").mkdir()
    born = await _svc(tmp_path / "born", seed=3, error_burst=(40, 47), born={0: 20})
    full = await _svc(tmp_path / "full", seed=3, error_burst=(40, 47))
    kw = {"source": "default", "suggestion": "RED:otel_http", "reference": "previous", **RANGE}
    b = (await born.binding_verdict(**kw))["roles"]["errors"]
    f = (await full.binding_verdict(**kw))["roles"]["errors"]
    assert b["status"] == f["status"] == "changed" and b["source"] == "special_cause"
    assert "absent_as_zero" in b["caveats"]
    assert any("born inside the window: " in n for n in b["notes"])
    # the steps before birth are counted (as 0), not excluded from both sides
    assert not any("excluded, not counted as 0" in n for n in b.get("notes", []))
    # an error series present everywhere carries no absent_as_zero
    assert "absent_as_zero" not in f.get("caveats", [])
    assert not any(v.get("caveat") == "absent_as_zero" for v in f["variation"])
    # the MCP tool
    mcp = build_mcp(full, "http://ui")
    async with Client(mcp) as c:
        res = await c.call_tool(
            "binding_verdict",
            {"suggestion": "RED:otel_http", "range": "1h", "step": "1m", "reference": "previous"},
        )
    out = json.loads(res.content[0].text)
    assert out["roles"]["errors"]["status"] == "changed"
    assert out["summary"]["moved"][0] == "errors"
    # vv0: a member without an error series counts 0 errors where its requests report (born on
    # the first error, as analyze reads it via born_counters): the role carries the
    # absent_as_zero caveat and a measurement-system item, but the burst is still a special
    # cause (a stated assumption, not untrusted data).
    (tmp_path / "errorless").mkdir()
    svc = await _svc(
        tmp_path / "errorless", seed=3, error_burst=(40, 47), members=3, errorless=(2,)
    )
    out = await svc.binding_verdict(
        source="default", suggestion="RED:otel_http", reference="previous", **RANGE
    )
    e = out["roles"]["errors"]
    assert e["status"] == "changed" and e["source"] == "special_cause"
    assert "absent_as_zero" in e["caveats"] and "absent_as_zero" in out["caveats"]
    [item] = [v for v in e["variation"] if v.get("caveat") == "absent_as_zero"]
    assert item["source"] == "measurement_system" and "live sibling" in item["finding"]
    assert any("without an error series counted as 0 errors" in n for n in e["notes"])
    assert "absent_as_zero" not in out["roles"]["rate"].get("caveats", [])
    # a change on data with measurement issues is source undetermined
    from telemetry_nerd.core import verdict_ops
    from tests.unit.compute_loopback import loopback

    svc = loopback(full)  # the patch is in this process
    real = verdict_ops.measurement_caveats
    # every role's data comes from a partial fetch
    monkeypatch.setattr(verdict_ops, "measurement_caveats", lambda meta: [*real(meta), "partial"])
    out = await svc.binding_verdict(
        source="default", suggestion="RED:otel_http", reference="previous", **RANGE
    )
    e = out["roles"]["errors"]
    assert e["status"] == "changed" and e["source"] == "undetermined"
    assert {v["source"] for v in e["variation"]} == {"undetermined", "measurement_system"}
    assert "source undetermined" in e["text"]
    assert out["roles"]["rate"]["source"] == "common_cause"  # no change: still the envelope


async def test_a_percentile_gauge_latency_role_and_the_littles_model_check(tmp_path):
    svc = await _svc(tmp_path, seed=3, latency_shift=20, p99_gauge=True)
    svc.ws.bind(
        "default", "RED", "checkout",
        {"rate": "http_server_requests_total", "errors": "http_server_requests_total",
         "duration": "http_server_p99_seconds"},
        "claude", "claude", confidence=0.9, basis="test",
    )  # fmt: skip
    out = await svc.binding_verdict(source="default", kind="RED", key="checkout", **RANGE)
    d = out["roles"]["duration"]
    assert d["form"] == "value" and d["status"] == "changed" and d["direction"] == "higher"
    assert "threshold" not in d
    # a Little's law binding carries the model check on concurrency
    out = await svc.binding_verdict(
        source="default", suggestion="littles_law:otel_http", reference="previous", **RANGE
    )
    c = out["roles"]["concurrency"]
    assert "model_check" in c
    mc = c["model_check"]
    assert "error" in mc or (mc["verdict"] and "not a test in this family" in mc["note"])
    if "error" not in mc:
        assert mc["variation"] and all(
            v in out["variation"] for v in ({**x, "role": "concurrency"} for x in mc["variation"])
        )
    assert set(out["roles"]) == {"arrival_rate", "latency", "concurrency"}


async def test_use_saturation_episode_is_at_capacity_and_annotates_the_group(tmp_path):
    svc = await _svc(tmp_path, seed=7, saturation=(20, 40))
    svc.ws.binding_accept("default", "USE:node_cpu", basis="test", overrides={"errors": None})
    g = await svc.show_binding(source="default", kind="USE", key="node:cpu", **RANGE)
    out = await svc.binding_verdict(group=g.id, reference="previous")
    roles = out["roles"]
    u, s = roles["utilization"], roles["saturation"]
    assert u["status"] == s["status"] == "changed" and u.get("at_capacity")
    assert u["near_bound"]["bound"] == 1.0 and u["near_bound"]["runs"]
    assert u["members"]["judged"] == 2 and len(u["members"]["changed"]) == 2
    assert roles["errors"]["status"] == "gap"
    assert out["group"] == g.id
    g2 = svc.ws.group_get(g.id)
    rv = {r.role: r.verdict for r in g2.roles}
    assert rv["utilization"]["status"] == "changed" and rv["utilization"]["at_capacity"]
    assert rv["utilization"]["source"] == "special_cause"  # the group card's badge reads it
    assert rv["errors"] is None  # the gap card stays a gap
    assert g2.verdict["moved"] and g2.verdict["reference"] == "previous time ranges"
    snap = svc.ws.snapshot()
    assert snap["groups"][0]["verdict"]["text"] == out["summary"]["text"]


# --- principle 16 (8jjy): a count change is labelled only when it holds under the cautious
# dispersion ------------------------------------------------------------------------------------
def test_counts_flagged_only_under_the_median_dispersion_do_not_hold_under_the_cautious():
    """Three reference windows at independence, one far noisier (6 quiet steps, 6 busy, in
    turn: phi ~2.7 per step, x tau ~3.3 from its runs): the typical model (median phi) flags
    now's doubled level, the cautious one (the noisiest reference window) does not, so the
    change holds only under the optimistic model. Blocks stay at >= 5 expected events (1 step
    here; t582: no longer coarsened to 5 clusters under the cautious phi)."""
    req = np.full(60, 3000.0)
    noisy = np.where(np.arange(60) % 12 < 6, 2.0, 10.0)
    refs = [(np.full(60, 6.0), req)] * 3 + [(noisy, req)]
    j = judge_counts(
        (np.full(60, 12.0), req), refs, T, STEP_MS, alpha_level=0.0083, alpha_episode=0.0083
    )
    assert j.status == "changed" and j.level.flagged and not j.episodes
    dp = j.dispersion
    assert j.block == 1 and dp.source == "reference_max"
    assert max(dp.reference) == pytest.approx(2.72, abs=0.01)  # phi; x tau in typical, cautious
    assert dp.typical < dp.cautious == pytest.approx(max(dp.reference) * dp.tau)
    assert j.level_cautious.p > j.level.p and not j.level_cautious.flagged
    assert not j.holds_cautious


@pytest.mark.calibration
def test_clustered_errors_raise_no_episode_at_the_family_alpha():
    """8jjy: errors in negative-binomial clusters (size ~5, heterogeneous across windows) in
    now and the reference: per-step blocks left skewed residuals that drifted the CUSUM (14%
    false alarms); blocks of >= 5 clusters under the cautious phi kept it at the family alpha
    (1.5% of 400), and since t582 the CUSUM's h simulated under the cautious phi on per-step
    blocks does (0.8% of 400)."""
    sc = Scenario(error_cluster=5, cluster_sd=0.5)
    n = 150
    flagged = sum(
        judge_roles(red_inputs(cycles(s, sc, null=sc)), T, STEP_MS)[0]["errors"].judgement.status
        == "changed"
        for s in range(n)
    )
    assert flagged / n <= 0.05 + 2.6 * math.sqrt(0.05 * 0.95 / n)


def test_the_count_null_medians_cusum_and_cached_h_match_the_direct_computation(monkeypatch):
    """69ix.8: the row medians are np.median's, the CUSUM peaks a per-row loop's, and
    CountNull.h is _null_h over its own draw (the Python path, with or without the Rust kernel
    installed), cached on its inputs."""
    rng = np.random.default_rng(3)
    for n in (1, 7, 60):
        x = rng.normal(size=(50, n))
        assert np.array_equal(verdicts._median_rows(x), np.median(x, axis=1, keepdims=True))
    z = rng.normal(size=(20, 12))
    z[:, 3] = np.nan
    want = []
    for row in z:
        hi = lo = top = 0.0
        for v in np.nan_to_num(row):
            hi, lo = max(0.0, hi + v - CUSUM_K), max(0.0, lo - v - CUSUM_K)
            top = max(top, hi, lo)
        want.append(top)
    assert np.array_equal(verdicts._cusum_peaks(z), want)
    monkeypatch.setattr(verdicts, "_nullsim", None)
    verdicts._count_null_h.cache_clear()
    nb = rng.uniform(800, 1200, 30)
    nb[4] = 0.0
    ok = nb > 0
    cn = CountNull(nb * 0.01, nb, ok, 2.5, 1.2, True, 2000)
    h = verdicts._null_h(cn.draw(), 15, True, 0.3, 1.1, 1.05, 0.01)
    assert cn.h(15, True, 0.3, 1.1, 1.05, 0.01) == h
    assert cn.h(15, True, 0.3, 1.1, 1.05, 0.01) == h
    assert verdicts._count_null_h.cache_info().hits == 1
    assert cn.h(None, True, 0.3, 1.1, 1.05, 0.01) != h  # the step's phase is in the key


@pytest.mark.skipif(verdicts._nullsim is None, reason="the Rust kernel (tn_nullsim) is absent")
def test_the_rust_count_null_matches_the_numpy_one_within_its_simulation_noise():
    """69ix.8: the Rust kernel's h (its own RNG stream) is seeded, and within the simulation's
    noise of numpy's (sd of h ~2-3% at 7200 windows; 4 sd here)."""
    nb = np.linspace(800, 1200, 60)
    nb[[7, 41]] = 0.0
    ok = nb > 0
    args = (31, True, 0.3, 1.1, 1.05, 0.05 / 6)
    rs = CountNull(nb * 0.01, nb, ok, 3.0, 1.3, True, 7200)
    py = verdicts._null_h(rs.draw(), *args)
    h = verdicts._count_null_h.__wrapped__(
        *(x.tobytes() for x in (rs.m, rs.nb, rs.ok)), 3.0, 1.3, True, 7200, *args
    )
    assert h == verdicts._count_null_h.__wrapped__(
        *(x.tobytes() for x in (rs.m, rs.nb, rs.ok)), 3.0, 1.3, True, 7200, *args
    )
    assert abs(h - py) < 4 * 0.03 * py


def test_a_clustered_count_window_keeps_its_blocks_and_simulates_its_cusum_threshold():
    """t582: a x3 error burst (min 30-37) on the share's rate jitter (cautious phi ~1.7 per
    step). Coarsened to 5 clusters a block, seed 7 had 2-step blocks, h 14.3 and no episode;
    per-step blocks under a CUSUM h simulated at the cautious phi (negative-binomial counts,
    each window centred on its own median) catch it as a burst."""
    sc = Scenario(error_burst=(30, 37), error_factor=3)
    j = judge_roles(red_inputs(cycles(7, sc)), T, STEP_MS)[0]["errors"].judgement
    assert j.status == "changed" and j.block == 1 and j.pattern == "burst"
    assert "skewed_counts" in j.caveats  # the simulated h above the normal one
    assert _min(j.onset.lo_ms) <= 30 <= _min(j.onset.hi_ms)
    # clustered errors (size ~5): the simulated h sits far above the normal one
    cl = Scenario(error_cluster=5, cluster_sd=0.5)
    j = judge_roles(red_inputs(cycles(3, cl, null=cl)), T, STEP_MS)[0]["errors"].judgement
    assert j.status == "no_change" and j.block == 1 and "skewed_counts" in j.caveats
    assert j.stage.h > 1.5 * cusum_h(60, 0.05 / 6)


@pytest.mark.calibration
def test_an_error_burst_keeps_its_power_amid_rate_jitter_and_clustered_errors():
    """t582, 400 seeds (scripts/calibrate_verdicts.py), before -> after: x3 burst 80.0% ->
    97.0%, amid clustered errors (size ~5) 0% -> 3.5%, x10 amid clustered errors ~1.5% ->
    34%; clustered nulls 0-1.5% -> 0.5-1.0%."""
    n = 100
    assert _flag_rate(Scenario(error_burst=(30, 37), error_factor=3), None, "errors", n) >= 0.9 * n
    cl = Scenario(error_cluster=5, cluster_sd=0.5)
    burst = Scenario(error_burst=(30, 37), error_cluster=5, cluster_sd=0.5)
    assert _flag_rate(burst, cl, "errors", n) >= 0.2 * n
    for null in (
        Scenario(error_cluster=20, cluster_sd=0.5),
        Scenario(error_cluster=5, cluster_sd=1),
    ):
        bound = 0.05 + 2.6 * math.sqrt(0.05 * 0.95 / n)
        assert _flag_rate(null, null, "errors", n) <= bound * n


def test_counts_after_an_all_zero_reference_have_no_cautious_model_and_are_insufficient():
    """09qv.11: no reference events -> the typical model is independence (phi = 1) and the
    reference cannot bound the dispersion: the cautious model does not apply. The judged
    window's own dispersion (8jjy's cautious bound until then) no longer stands in: one window,
    inflated by the change, blind to an episode as long as the window. A burst of 2000 errors
    in 4 minutes, or the same spread evenly: the typical model sees a change, the role is
    insufficient data (dispersion_estimable), the typical result kept as context."""
    req = np.full(60, 3000.0)
    zero = (np.zeros(60), req)
    burst = np.zeros(60)
    burst[30:34] = 500.0
    even = np.random.default_rng(3).poisson(2000 / 60, 60).astype(float)
    for now in (burst, even):
        j = judge_counts((now, req), [zero] * 7, T, STEP_MS, alpha_level=0.0083,
                         alpha_episode=0.0083)  # fmt: skip
        assert j.status == "insufficient" and j.flagged_typical and j.direction == "higher"
        assert j.level.flagged and j.level_cautious is None and not j.holds_cautious
        dp = j.dispersion
        assert dp.typical == 1.0 and dp.cautious is None and dp.source == "not_estimable"
        assert not dp.reference and dp.pooled is None and dp.windows == 0
        assert j.failed.name == "dispersion_estimable"
        assert j.failed.observed == "no event in the 7 reference windows"
    # the wire: insufficient data naming the condition, source undetermined, the typical model's
    # change as context (no direction, pattern or onset of its own)
    from types import SimpleNamespace

    from telemetry_nerd.core.binding_view import RolePlan
    from telemetry_nerd.core.verdict_ops import VerdictOps, _Role, movers

    j = judge_counts((burst, req), [zero] * 7, T, STEP_MS, alpha_level=0.0083,
                     alpha_episode=0.0083)  # fmt: skip
    ds = SimpleNamespace(record_statistics=lambda _: None, meta=lambda _: None)
    ops = VerdictOps(SimpleNamespace(datasets=ds))  # type: ignore[arg-type]
    plan = RolePlan("errors", "errors_total", "error_ratio", "errors?")
    d = ops._wire("errors", _Role(plan), RoleResult(j, 0.0083, 0.0083), 7, T, STEP_MS)
    assert d["status"] == "insufficient" and d["source"] == "undetermined"
    assert d["insufficient"]["condition"] == "dispersion_estimable"
    assert "direction" not in d and "onset" not in d and "typical_only" not in d
    assert d["typical_change"]["direction"] == "higher" and d["typical_change"]["onset"]
    assert d["label_rests_on"] == "cautious"
    assert d["level"]["test"] == "exact_conditional" and "exact conditional" in d["method"]
    m = d["models"]
    assert m["typical"]["flagged"] and not m["cautious"]["applies"]
    assert m["cautious"]["p"] is None and m["cautious"]["dispersion"] is None
    assert "the cautious model does not apply" in m["text"]
    assert "never the judged window's own" in d["method"]
    ev = d["evidence"][0]
    assert ev["source"] == "undetermined" and "p_cautious" not in ev["params"]
    assert (
        "the cautious model does not apply (insufficient data, dispersion_estimable"
        in (d["variation"][0]["finding"])
    )
    assert d["text"].startswith("errors: insufficient (insufficient data (dispersion_estimable)")
    s = VerdictOps._summary(
        None,
        {"errors": d},
        {"errors": RoleResult(j, 0.0083, 0.0083)},
        movers({"errors": d}, {}, order_onsets({})),
    )  # type: ignore[arg-type]
    assert s["moved"] == [] and s["insufficient"] == ["errors"] and s["undetermined"] == []
    assert "Insufficient data: errors (dispersion_estimable: no event in the 7" in s["text"]


def test_counts_after_an_all_zero_reference_use_the_exact_conditional_level_test():
    """p9gx: 100 errors spread over now after 4 empty reference windows. The logit-t on
    continuity-corrected zeros gave p ~0.04 (not flagged at 0.0083); the exact conditional test
    gives p = s^A, s = 1/5 now's share of the requests, under the typical model (independence);
    the cautious model does not apply (09qv.11: the reference cannot bound the dispersion)."""
    req = np.full(60, 3000.0)
    zero = (np.zeros(60), req)
    now = np.random.default_rng(1).poisson(100 / 60, 60).astype(float)
    j = judge_counts((now, req), [zero] * 4, T, STEP_MS, alpha_level=0.0083,
                     alpha_episode=0.0083)  # fmt: skip
    assert j.level.test == "exact"
    assert j.level.p == pytest.approx(0.2 ** now.sum())
    # 09qv.11: the typical model's change; no cautious model on an all-zero reference
    assert j.status == "insufficient" and j.flagged_typical and j.direction == "higher"
    assert j.level_cautious is None and not j.holds_cautious
    # a single error is no evidence: p = s
    one = np.zeros(60)
    one[30] = 1.0
    j = judge_counts((one, req), [zero] * 4, T, STEP_MS, alpha_level=0.0083,
                     alpha_episode=0.0083)  # fmt: skip
    assert j.level.p == pytest.approx(0.2) and j.status == "no_change"
    # with reference events the t stays
    some = (np.full(60, 1.0), req)
    j = judge_counts((now, req), [some] * 4, T, STEP_MS, alpha_level=0.0083,
                     alpha_episode=0.0083)  # fmt: skip
    assert j.level.test == "t"


def _errors_rate(sc, null, n, cautious, k=4):
    """The errors role's rate of special causes (cautious) or of changes the typical model sees
    (changed, or insufficient for want of a cautious dispersion: `flagged_typical`, 09qv.11)."""
    hits = 0
    for s in range(n):
        res = judge_roles(red_inputs(cycles(s, sc, k=k, null=null)), T, STEP_MS)[0]
        j = res["errors"].judgement
        hits += j.holds_cautious if cautious else j.status == "changed" or j.flagged_typical
    return hits / n


@pytest.mark.calibration
def test_errors_after_an_all_zero_reference_are_caught_without_false_alarms():
    """p9gx: an error counter whose 4 reference windows saw no error. ~10 independent errors in
    now's hour: flagged 0/400 by the logit-t, 98% (special) by the exact test (400 seeds,
    scripts/calibrate_verdicts.py). Nulls: ~1 independent error an hour in every window (the
    reference often empty) flags at most the family alpha; ~5 an hour in clusters of ~10 holds
    under the cautious model at most at it (the typical model, independence, flags 13.8% since
    dxy3: shown undetermined).

    09qv.11: after an all-zero reference the cautious model does not apply (the judged
    window's own dispersion no longer stands in for it: dispersion_estimable): the typical
    model still sees ~10 errors in now's hour (99.8%), as insufficient data, never special
    (98% special before)."""
    n = 150
    bound = 0.05 + 2.6 * math.sqrt(0.05 * 0.95 / n)
    none = Scenario(error_share=0.0)
    born = Scenario(error_share=10 / (3000 * 60))
    assert _errors_rate(born, none, n, False) >= 0.9
    assert _errors_rate(born, none, 20, True) == 0.0
    rare = Scenario(error_share=1 / (3000 * 60))
    assert _errors_rate(rare, rare, n, False) <= bound
    clustered = Scenario(error_share=5 / (3000 * 60), error_cluster=10, cluster_sd=0.5)
    assert _errors_rate(clustered, clustered, n, True) <= bound


def _spread(k: int) -> np.ndarray:
    a = np.zeros(60)
    np.add.at(a, np.linspace(0, 59, k).astype(int), 1.0)
    return a


def test_counts_on_a_sparse_reference_use_the_exact_test_blended_into_the_t():
    """dxy3: 1 error in each of 4 reference windows (1 expected per window: the exact test
    alone), now 12. The logit-t on continuity-corrected ones gives p ~0.1; the exact
    conditional test P(Bin(16, 1/5) >= 12) flags it (one-sided: 2 x 0.8^4 >= alpha, the
    reference cannot show a fall). At 3 a window the p is the log-linear blend (t weight
    log 3 / log 5), above the exact's; from 5 a window the t alone. Wire: test, t_weight, the
    method text."""
    from telemetry_nerd.analysis.stats import binom_tail
    from telemetry_nerd.analysis.verdicts import exact_count_p, sparse_weight

    req = np.full(60, 3000.0)
    kw = {"alpha_level": 0.0083, "alpha_episode": 0.0083}
    j = judge_counts((_spread(12), req), [(_spread(1), req)] * 4, T, STEP_MS, **kw)
    assert j.level.test == j.level_cautious.test == "exact"
    assert j.level.p == pytest.approx(binom_tail(12, 4, 0.2))
    assert j.status == "changed" and j.direction == "higher"
    # 09qv.11: 4 reference events bound their clustering loosely (4 clusters: the pooled phi 1
    # at its 95% upper bound, 4 / chi2_0.05(4) = 5.6); 12 events are then ~2 clusters
    dp = j.dispersion
    assert dp.source == "reference_upper" and dp.clusters == pytest.approx(4.0, rel=1e-4)
    assert dp.cautious == pytest.approx(4 / chi2_isf(0.95, 4), rel=1e-4)
    assert not j.holds_cautious and j.conditions[-1].met
    j = judge_counts((_spread(15), req), [(_spread(3), req)] * 4, T, STEP_MS, **kw)
    lv = j.level
    assert lv.test == "blend" and lv.t_weight == pytest.approx(math.log(3) / math.log(5))
    pe = exact_count_p(15, 12, 0.2, 1.0, 0.0083)
    assert pe < lv.p < 0.05 and lv.flagged
    j = judge_counts((_spread(25), req), [(_spread(5), req)] * 4, T, STEP_MS, **kw)
    assert j.level.test == "t" and sparse_weight(5.0) == 1.0
    # a fall can show once the reference holds enough events: two-sided, the nearer tail
    assert exact_count_p(0, 40, 0.2, 1.0, 0.0083) == pytest.approx(2 * 0.8**40)
    assert exact_count_p(0, 4, 0.2, 1.0, 0.0083) == 1.0
    # wire
    from types import SimpleNamespace

    from telemetry_nerd.core.binding_view import RolePlan
    from telemetry_nerd.core.verdict_ops import VerdictOps, _Role

    j = judge_counts((_spread(15), req), [(_spread(3), req)] * 4, T, STEP_MS, **kw)
    ds = SimpleNamespace(record_statistics=lambda _: None, meta=lambda _: None)
    ops = VerdictOps(SimpleNamespace(datasets=ds))  # type: ignore[arg-type]
    plan = RolePlan("errors", "errors_total", "error_ratio", "errors?")
    d = ops._wire("errors", _Role(plan), RoleResult(j, 0.0083, 0.0083), 4, T, STEP_MS)
    assert d["level"]["test"] == "exact_t_blend" and d["level"]["t_weight"] == 0.68
    assert "the reference is sparse (3.0 expected clusters a window" in d["method"]
    assert "p is p_exact^0.32 x max(p_exact, p_t)^0.68, p_exact the exact" in d["method"]


@pytest.mark.calibration
def test_errors_on_a_sparse_reference_are_caught_without_false_alarms():
    """dxy3: ~1 error an hour in the reference windows (1-3 events in all, often), ~10 in now's
    hour: the logit-t flagged 2%, the exact test 88% (82% special; 400 seeds,
    scripts/calibrate_verdicts.py). Nulls, the errors role: ~1 and ~3 independent errors an
    hour, ~3 an hour whose rate varies between windows (log-sd 0.5: the exact test's one-rate
    assumption broken) flag at most the family alpha; ~3 an hour in clusters of ~3 holds under
    the cautious model at most at it (the typical model, independence, flags ~7%: shown
    undetermined).

    09qv.11: the cautious dispersion is the reference's own pooled one at its 95% upper bound
    on the clusters it saw (1-3 events bound their clustering loosely: x5.6 at 4); the judged
    window's own no longer stands in. ~10 in now's hour after ~1 an hour: the typical model
    still sees it (88%: 73% changed, 15% insufficient: dispersion_estimable), special 82% ->
    2% (400 seeds)."""
    n = 150
    bound = 0.05 + 2.6 * math.sqrt(0.05 * 0.95 / n)
    assert _errors_rate(Scenario(error_share=10 / (3000 * 60)), SPARSE_1H, n, False) >= 0.7
    for null in (SPARSE_1H, SPARSE_3H, SPARSE_3H_VARYING):
        assert _errors_rate(null, null, n, False) <= bound
    assert _errors_rate(SPARSE_3H_CLUSTERED, SPARSE_3H_CLUSTERED, n, True) <= bound


@pytest.mark.calibration
def test_errors_in_episodes_as_long_as_a_window_are_never_special_at_more_than_the_role_alpha():
    """09qv.11: errors in episodes as long as a window (~30 an hour in 30% of the windows, none
    in the rest; independent, or in clusters of ~5). With the reference clean and an episode in
    now, the judged window's own dispersion (the cautious one until then) saw no clustering:
    special 8.5% / 3.8% of 400 seeds, against the role's ~1.7% (two detectors at 0.05 / 6). The
    cautious model now needs the reference to bound the dispersion: special 0% / 0% (the
    typical model's flags insufficient, 8.5% / 8.8%). Three reference windows of clustered
    errors whose cluster size varies a lot between windows (log-sd 1): special at most the
    family alpha (2.8%)."""
    from .verdict_sim import EPISODES, EPISODES_CLUSTERED, HETEROGENEOUS

    n = 150
    role = 2 * 0.05 / 6
    bound = role + 2.6 * math.sqrt(role * (1 - role) / n)
    for null in (EPISODES, EPISODES_CLUSTERED):
        assert _errors_rate(null, null, n, True) <= bound
    family = 0.05 + 2.6 * math.sqrt(0.05 * 0.95 / n)
    assert _errors_rate(HETEROGENEOUS, HETEROGENEOUS, n, True, k=3) <= family


def test_counts_whose_events_fell_in_one_reference_window_have_no_cautious_model():
    """09qv.11: a reference whose events all fell in one window cannot bound the dispersion
    (one window's clustering: dispersion_estimable needs events in >= 2), so a change the
    typical model sees is insufficient data; events in two windows give the pooled bound."""
    req = np.full(60, 3000.0)
    zero = (np.zeros(60), req)
    rng = np.random.default_rng(2)
    one, two = ((rng.poisson(10, 60).astype(float), req) for _ in range(2))
    now = rng.poisson(10, 60).astype(float)
    now[30:34] += 300  # an episode the typical model sees
    kw = {"alpha_level": 0.0083, "alpha_episode": 0.0083}
    j = judge_counts((now, req), [one, zero, zero, zero], T, STEP_MS, **kw)
    assert j.status == "insufficient" and j.flagged_typical and j.episodes
    assert j.dispersion.windows == 1 and j.dispersion.cautious is None
    assert j.failed.observed == "603 events in the 4 reference windows, all in one of them"
    j = judge_counts((now, req), [one, two, zero, zero], T, STEP_MS, **kw)
    dp = j.dispersion
    assert dp.windows == 2 and dp.upper > dp.pooled and dp.cautious >= dp.upper
    assert j.conditions[-1].name == "dispersion_estimable" and j.conditions[-1].met
    assert j.status == "changed" and not j.flagged_typical and j.holds_cautious


_SHARDS, _PER_SHARD = 6, 20  # ~2.5 s a seed through the service: shards fit the test timeout


def _binom_sf(k: int, n: int, p: float) -> float:
    """P(X >= k), X ~ Binomial(n, p)."""
    return sum(math.comb(n, i) * p**i * (1 - p) ** (n - i) for i in range(k, n + 1))


@pytest.mark.calibration
@pytest.mark.parametrize("shard", range(_SHARDS))
async def test_quiet_red_verdicts_through_the_service_flag_at_most_the_family_alpha(
    tmp_path, shard
):
    """zmx8: the service path (fetch, rate, the histogram's latency threshold, the family) on
    the scenario source with no change. Its level jitter once stepped at a clock hour inside
    every window (a real change): 10/40 seeds flagged; per-window jitter: 2/200.

    Each shard of 20 seeds fails when more flag than a rate of 0.05 makes likely (exact
    binomial, 1% over the shards: > 5 of 20); at the old 25% the shards fail with ~94%."""
    n, flagged = _PER_SHARD, 0
    for s in range(shard * n, (shard + 1) * n):
        (tmp_path / str(s)).mkdir()
        svc = await _svc(tmp_path / str(s), seed=s)
        out = await svc.binding_verdict(
            source="default", suggestion="RED:otel_http", reference="previous", **RANGE
        )
        flagged += any(r["status"] == "changed" for r in out["roles"].values())
        _DRAWS.clear()
    k = next(k for k in range(n + 1) if _binom_sf(k + 1, n, 0.05) <= 0.01 / _SHARDS)
    assert flagged <= k, (flagged, n)


def test_a_change_only_the_typical_model_sees_is_undetermined_in_the_summary_not_a_mover():
    """9c1o: rare clustered errors after an all-zero reference flag the typical model ~6.8% of
    the time; that role is labelled undetermined and the summary does not count it as moved,
    nor does it take a place in the onset order."""
    from telemetry_nerd.analysis.verdicts import Judgement, Onset, RoleResult, order_onsets
    from telemetry_nerd.core.verdict_ops import VerdictOps, movers

    t0 = 1_000_000
    results = {
        "errors": RoleResult(Judgement("count", "changed", onset=Onset(t0, t0 - 60_000, t0 + 60_000, "cusum")), 0.01, 0.01),
        "latency": RoleResult(Judgement("value", "changed", onset=Onset(t0 + 600_000, t0 + 540_000, t0 + 660_000, "cusum")), 0.01, 0.01),
        "traffic": RoleResult(Judgement("count", "no_change"), 0.01, 0.01),
    }  # fmt: skip
    roles = {
        "errors": {"status": "changed", "typical_only": True, "text": "errors: changed"},
        "latency": {"status": "changed", "text": "latency: changed"},
        "traffic": {"status": "no_change", "text": "traffic: no change"},
    }
    full = order_onsets(
        {r: res.judgement.onset for r, res in results.items() if res.judgement.onset}
    )
    assert full.order == ["errors", "latency"]
    order = movers(roles, results, full)
    assert order.order == ["latency"]
    s = VerdictOps._summary(None, roles, results, order)  # type: ignore[arg-type]
    assert s["moved"] == ["latency"] and s["undetermined"] == ["errors"]
    assert s["text"].startswith("First latency") and "Undetermined: errors" in s["text"]
    del roles["latency"], results["latency"]
    s = VerdictOps._summary(None, roles, results, movers(roles, results, full))  # type: ignore[arg-type]
    assert s["moved"] == [] and "No golden signal moved" in s["text"]
    assert "Undetermined: errors" in s["text"]


# --- 09qv.4: the level test's noise floor (principle 19) ----------------------------------------
def _gauge(now: Gauge, null: Gauge, seed: int = 0):
    cs = gauge_cycles(seed, now, null)
    return judge_values(cs[0], list(cs[1:]), T, STEP_MS, alpha_level=0.01, alpha_episode=0.01)


def test_a_constant_reference_is_judged_by_the_exact_level_model():
    """A reference constant at one value has no noise to judge by (a sd of 0 gave p = 0 for any
    change): the level test does not apply (noise_floor), the exact level model does (09qv.4).
    A value held at another constant is an exact change, its size reported (+0.001 too); its
    label rests on the cautious model (level changes at random times, rare enough that 4 x 60
    reference steps saw none: p <= 58 / (e 242) ~ 0.088), so undetermined here. A blip is
    insufficient data; the same constant an exact no change."""
    j = _gauge(Gauge(at=30, tiny=0.001), Gauge())
    assert j.status == "changed" and j.level is None and j.exact is not None
    assert j.direction == "higher" and j.pattern == "shift" and j.onset.basis == "exact_level"
    assert _min(j.onset.at_ms) == 30 and j.exact.delta == pytest.approx(0.001)
    assert j.exact.p_cautious == pytest.approx(58 / (math.e * 242))
    assert not j.holds_cautious  # changed, source undetermined (principle 16)
    names = [c.name for c in j.conditions]
    assert names == ["noise_floor", "reference_constant", "now_held", "change_size"]
    assert j.conditions[0].met is False and all(c.met for c in j.conditions[1:])
    assert "exact level change 0.001 (3 -> 3.001)" in j.reasons[0]
    # held from the window's start: a level, no onset inside the window
    j = _gauge(Gauge(4.0), Gauge())
    assert j.status == "changed" and j.pattern == "level" and j.onset.basis == "before_window"
    # a 3-step window (one possible start of a 3-step run) after 140 x 3 reference steps:
    # special cause (p <= 1 / (e (B + 2)) < alpha)
    j = judge_values(np.full(3, 4.0), [np.full(3, 3.0)] * 140, T[:3], STEP_MS, alpha_level=0.01,
                     alpha_episode=0.01)  # fmt: skip
    assert j.status == "changed" and j.pattern == "level" and j.holds_cautious
    assert j.exact.p_cautious == pytest.approx(1 / (math.e * 422))
    # a gap before now (a day back): a run from the window's start may have begun in it
    ref = [np.full(60, 3.0)] * 7
    j = judge_values(np.full(60, 4.0), ref, T, STEP_MS, alpha_level=0.01, alpha_episode=0.01,
                     gap_steps=1380)  # fmt: skip
    assert j.exact.p_cautious == 1.0  # (58 + 1380) / (e 422), capped
    # a blip of 2 steps: insufficient (neither model applies)
    j = _gauge(Gauge(at=30, to=4.0, until=32), Gauge())
    assert j.status == "insufficient" and j.stage is None and j.exact is not None
    assert [c.met for c in j.conditions] == [False, True, False]
    assert "insufficient data (now_held)" in j.reasons[0] and "hint" in j.reasons[0]
    assert "constant_reference" in j.caveats
    j = _gauge(Gauge(), Gauge())
    assert j.status == "no_change" and "exact" in j.reasons[0] and j.now_value == 3.0
    assert not j.holds_cautious
    # a coarser series interval: runs counted in readings (3 readings of 2 steps), caveat
    j = judge_values(np.r_[np.full(56, 3.0), np.full(4, 4.0)], ref, T, STEP_MS,
                     alpha_level=0.01, alpha_episode=0.01, interval_steps=2.0)  # fmt: skip
    assert j.status == "insufficient" and "sample_and_hold" in j.caveats


def test_an_integer_gauge_takes_its_resolution_as_the_level_floor():
    """An integer gauge at 3 read at 2 or 4 in 1% of steps: no noise within the windows (MAD 0),
    so a window's level variance is at least q^2 / 12 (q = its resolution). Seed 1997 (3 rare
    readings now, 1 in the reference) had the level flagged at p = 0.004; seed 37 (1 now, 4
    constant reference windows) at p = 0, now insufficient data. A step of two units over half
    the window is still found by the episode detector."""
    j = _gauge(Gauge(flip=0.01), Gauge(flip=0.01), seed=1997)
    [c] = j.conditions
    assert c.met and "resolution x1.33" in c.observed and j.status == "no_change"
    assert j.level is not None and j.level.p > 0.5
    j = _gauge(Gauge(flip=0.01), Gauge(flip=0.01), seed=37)
    assert j.status == "insufficient" and j.failed is not None
    j = _gauge(Gauge(flip=0.01, at=30, to=5.0), Gauge(flip=0.01), seed=1)
    assert j.status == "changed" and j.direction == "higher" and j.onset is not None
    # noise within the windows: the test as before, the condition met on it
    cs = cycles(1)
    j = judge_values(cs[0].rate, [c.rate for c in cs[1:]], T, STEP_MS, alpha_level=0.01,
                     alpha_episode=0.01)  # fmt: skip
    assert j.conditions[0].met and "robust sigma" in j.conditions[0].observed


def test_counts_meet_the_noise_floor_on_their_sampling_variance():
    zero = (np.zeros(60), np.full(60, 3000.0))
    born = (np.r_[np.zeros(30), np.full(30, 2.0)], np.full(60, 3000.0))
    j = judge_counts(born, [zero] * 4, T, STEP_MS, alpha_level=0.01, alpha_episode=0.01)
    c, d = j.conditions
    assert c.met and "exact conditional" in c.observed
    # 09qv.11: no cautious dispersion after an all-zero reference
    assert d.name == "dispersion_estimable" and d.met is False and j.status == "insufficient"


@pytest.mark.calibration
def test_quantised_gauges_raise_no_flag_and_keep_power_for_a_step_of_two_units():
    """09qv.4 sweep at the family alpha 5% (one role): before, a constant reference flagged a
    change of 0.001 in 100% of seeds and the quiet integer gauge (+-1 in 1% of steps) 4.7%
    (2000 seeds); now the exact level model states the change of 0.001 (100% changed, source
    undetermined: none special), the quiet gauge 0.1%; the step 3 -> 5 over half the window
    100% (exact on the constant references, the noise model's episode on the others)."""
    seeds = 600
    tiny = tiny_special = flips = step = 0

    def judged(seed: int, now: Gauge, null: Gauge):
        res = judge_roles(gauge_inputs(gauge_cycles(10_000 + seed, now, null)), T, STEP_MS)[0]
        return res["gauge"].judgement

    for seed in range(seeds):
        j = judged(seed, Gauge(at=30, tiny=0.001), Gauge())
        tiny += j.status == "changed"
        tiny_special += j.holds_cautious
        flips += judged(seed, Gauge(flip=0.01), Gauge(flip=0.01)).status == "changed"
        step += judged(seed, Gauge(flip=0.01, at=30, to=5.0), Gauge(flip=0.01)).status == "changed"
    print(f"constant + 0.001 {tiny} ({tiny_special} special), quiet flips {flips}, step 3 -> 5 "
          f"{step} of {seeds}")  # fmt: skip
    assert tiny == seeds and tiny_special == 0
    assert flips / seeds <= 0.01
    assert step / seeds >= 0.85


def _wire(role, res):
    from types import SimpleNamespace

    from telemetry_nerd.core.binding_view import RolePlan
    from telemetry_nerd.core.verdict_ops import VerdictOps, _Role

    ds = SimpleNamespace(record_statistics=lambda _: None, meta=lambda _: None)
    ops = VerdictOps(SimpleNamespace(datasets=ds))  # type: ignore[arg-type]
    return ops._wire(role, _Role(RolePlan(role, "replicas", "value", "replicas")), res, 4, T,
                     STEP_MS)  # fmt: skip


def test_a_role_whose_model_did_not_apply_is_insufficient_in_the_wire_and_the_summary():
    """09qv.4: a blip on a constant reference is insufficient data naming noise_floor (and the
    exact level model's now_held in the reasons), listed apart from undetermined (two
    applicable models disagreeing) in the summary."""
    from telemetry_nerd.core.verdict_ops import VerdictOps, movers

    cs = gauge_cycles(0, Gauge(at=30, to=4.0, until=31), Gauge())
    res = judge_roles(gauge_inputs(cs), T, STEP_MS)[0]["gauge"]
    d = _wire("saturation", res)
    assert d["status"] == "insufficient" and "source" not in d
    assert d["insufficient"]["condition"] == "noise_floor"
    assert d["conditions"][0]["met"] is False and "constant at 3" in d["insufficient"]["observed"]
    assert "saturation: insufficient (insufficient data (now_held)" in d["text"]
    roles = {"saturation": d, "rate": {"status": "no_change", "text": "rate: no change"}}
    results = {"saturation": res}
    s = VerdictOps._summary(None, roles, results, movers(roles, results, order_onsets({})))  # type: ignore[arg-type]
    assert s["insufficient"] == ["saturation"] and s["undetermined"] == []
    assert (
        "Insufficient data: saturation (noise_floor: every reference window constant" in s["text"]
    )


def test_an_exact_level_change_in_the_wire_and_the_summary():
    """09qv.4: replicas held at 3 through 4 reference windows, then at 4 for the whole window: an
    exact level change of +1 with both models; only the typical one holds it (p_cautious
    0.088): source undetermined, not a mover, named in the summary with the cautious bound."""
    from telemetry_nerd.core.verdict_ops import VerdictOps, movers

    res = judge_roles(gauge_inputs(gauge_cycles(0, Gauge(4.0), Gauge())), T, STEP_MS)[0]["gauge"]
    d = _wire("saturation", res)
    assert d["status"] == "changed" and d["source"] == "undetermined" and d["typical_only"]
    assert d["level"]["test"] == "exact_level" and d["level"]["level_difference"] == 1
    assert d["models"]["typical"]["flagged"] and not d["models"]["cautious"]["flagged"]
    assert d["label_rests_on"] == "cautious" and d["method"].startswith("exact level model")
    [ev] = d["evidence"]
    assert ev["name"] == "saturation_exact_level_change" and ev["value"] == 1
    roles = {"saturation": d}
    results = {"saturation": res}
    s = VerdictOps._summary(None, roles, results, movers(roles, results, order_onsets({})))  # type: ignore[arg-type]
    assert s["moved"] == [] and s["undetermined"] == ["saturation"]
    assert "saturation: exact level change 1: p = 0" in s["text"] and "p <= 0.088" in s["text"]
