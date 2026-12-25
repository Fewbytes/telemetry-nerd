"""The evidence-statistic side of the uncertainty policy (spec §5.3) that new ops build on."""

from __future__ import annotations

from telemetry_nerd.core.uncertainty import iter_statistics
from telemetry_nerd.core.wire import statistic
from telemetry_nerd.exchange import fmt


def test_iter_statistics_finds_nested_evidence():
    a, b = statistic("d1", "a", 1.0, [0, 2], "m", {}), statistic("d2", "b", 2.0, None, "m", {})
    out = {"series": [{"evidence": a}, {"x": {"evidence": b}}], "caveats": []}
    assert list(iter_statistics(out)) == [a, b]


def test_output_status_rules():
    src = {"caveats": ["partial"], "uncertainty": None}
    interval = {"caveats": [], "uncertainty": {"method": "m", "level": 0.9}}
    exact = {"caveats": [], "uncertainty": {"exact": True}}
    unknown = {"caveats": ["no_uncertainty"]}
    status = fmt.output_uncertainty_status
    assert status([src], declared=False, propagation=None) == fmt.NO_UNCERTAINTY
    assert status([src, exact], declared=True, propagation=None) is None
    assert status([interval], declared=True, propagation=None) == fmt.UNCERTAINTY_NOT_PROPAGATED
    assert status([interval], declared=True, propagation="delta method") is None
    assert status([interval, unknown], declared=True, propagation="delta method") == (
        fmt.INPUT_UNCERTAINTY_UNKNOWN
    )
