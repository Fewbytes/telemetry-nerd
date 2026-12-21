"""No empty tool result reads as evidence of absence (beads rbz, telemetry-nerd-5wb): query_distribution,
compare_seasonal, fleet and the Little's law check say what an empty answer does not show."""

from __future__ import annotations

import pytest

from telemetry_nerd.core.summary import ABSENCE_ADVICE

from .fakes import FakeSource, make_service


async def test_empty_answers_say_what_they_do_not_show(tmp_path):
    svc = make_service(tmp_path, FakeSource(name="default", n_series=0))
    out = await svc.query_distribution("lat_bucket", start="now-2h", end="now-1h")
    s = out["summary"]
    assert s["series_count"] == 0
    assert "lat_bucket" in s["empty_result"] and ABSENCE_ADVICE in s["empty_result"]
    # compare_seasonal
    ds = (await svc.query("up", start="now-2h", end="now-1h", step="1m"))["dataset"]
    out = await svc.compare_seasonal(ds)
    assert out["series"] == []
    assert "`up`" in out["empty_result"] and ABSENCE_ADVICE in out["empty_result"]
    # fleet names the honest alternative
    with pytest.raises(ValueError, match="0 series") as e:
        svc.fleet(ds)
    assert ABSENCE_ADVICE in str(e.value)
    # Little's law without concurrency data
    out = await svc.check_littles_law(
        arrival_rate="a_total", latency="lat_seconds", concurrency="inflight"
    )
    assert ABSENCE_ADVICE in out["summary"]
