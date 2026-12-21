import pyarrow as pa
import pytest

from telemetry_nerd.model.member_gaps import presence_expr
from telemetry_nerd.model.series import BUCKET_SCHEMA, FetchResult
from tests.unit.fakes import FakeSource, make_service

MINUTE = 60_000


class DeadExporterSource(FakeSource):
    """Member i1 of the presence query returns nothing from minute 20 to 40 of the range."""

    def __init__(self):
        super().__init__(n_series=3)
        self.exprs: list[str] = []

    async def fetch(self, expr, rng, step_ms):
        self.exprs.append(expr)
        res = await super().fetch(expr, rng, step_ms)
        if not expr.startswith("count without"):
            return res
        sid = sorted(res.series["series_id"].to_pylist(), key=lambda s: s)[1]
        lo, hi = rng.start_ms + 20 * MINUTE, rng.start_ms + 40 * MINUTE
        kept = [
            r
            for r in res.buckets.to_pylist()
            if not (r["series_id"] == sid and lo <= r["ts_ms"] < hi)
        ]
        return FetchResult(pa.Table.from_pylist(kept, schema=BUCKET_SCHEMA), res.series)


MEAN = 'sum(rate(lat_sum{service="payment"}[5m])) / sum(rate(lat_count{service="payment"}[5m]))'


async def test_mean_panel_locates_the_member_that_went_silent(tmp_path):
    svc = make_service(tmp_path, DeadExporterSource())
    ds = (await svc.query(MEAN, start="now-2h", end="now-1h", step="1m"))["dataset"]
    data = svc.panel_data(svc.show(ds, "Payment latency?").panel.id, width_px=2000)
    [c] = [c for c in data["located"] if c["code"] == "member_silent"]
    (start, end) = c["where"]["spans"][0]
    assert end - start == 20 * MINUTE
    assert "silent" in c["message"] and "2/3 members" in c["message"]
    assert "member_coverage_unknown" in [c["code"] for c in data["located"]]


async def test_plain_series_query_runs_no_presence_query(tmp_path):
    src = DeadExporterSource()
    svc = make_service(tmp_path, src)
    await svc.query("rate(lat_sum[5m])", start="now-2h", end="now-1h", step="1m")
    assert not any(e.startswith("count without") for e in src.exprs)


@pytest.mark.parametrize(
    ("expr", "presence"),
    [
        (MEAN, 'count without (__name__, le) (lat_sum{service="payment"})'),
        ("sum by (le) (rate(b_bucket[5m]))", "count without (__name__, le) (b_bucket)"),
        ("avg(up)", None),
    ],
)
def test_presence_expr_counts_members_of_first_range_selector(expr, presence):
    assert presence_expr(expr) == presence
