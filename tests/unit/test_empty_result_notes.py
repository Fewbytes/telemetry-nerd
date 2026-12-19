"""No empty tool result reads as evidence of absence (beads rbz, telemetry-nerd-5wb): query_distribution,
compare_seasonal, fleet and the Little's law check say what an empty answer does not show."""

from __future__ import annotations

import pytest

from telemetry_nerd.core.summary import ABSENCE_ADVICE

from .fakes import FakeSource, make_service


@pytest.fixture
async def empty_svc(tmp_path):
    return make_service(tmp_path, FakeSource(name="default", n_series=0))


async def test_empty_distribution_says_absence_of_evidence(empty_svc):
    out = await empty_svc.query_distribution("lat_bucket", start="now-2h", end="now-1h")
    s = out["summary"]
    assert s["series_count"] == 0
    assert "lat_bucket" in s["empty_result"] and ABSENCE_ADVICE in s["empty_result"]


async def test_empty_seasonal_comparison_says_absence_of_evidence(empty_svc):
    ds = (await empty_svc.query("up", start="now-2h", end="now-1h", step="1m"))["dataset"]
    out = await empty_svc.compare_seasonal(ds)
    assert out["series"] == []
    assert "`up`" in out["empty_result"] and ABSENCE_ADVICE in out["empty_result"]


async def test_fleet_of_no_series_names_the_honest_alternative(empty_svc):
    ds = (await empty_svc.query("up", start="now-2h", end="now-1h", step="1m"))["dataset"]
    with pytest.raises(ValueError, match="0 series") as e:
        empty_svc.fleet(ds)
    assert ABSENCE_ADVICE in str(e.value)


async def test_littles_law_without_concurrency_data_says_absence_of_evidence(empty_svc):
    out = await empty_svc.check_littles_law(
        arrival_rate="a_total", latency="lat_seconds", concurrency="inflight"
    )
    assert ABSENCE_ADVICE in out["summary"]
