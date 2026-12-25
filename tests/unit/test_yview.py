import polars as pl
import pytest
from pydantic import ValidationError

from telemetry_nerd.charts.spec import ChartSpec
from telemetry_nerd.charts.yview import YView
from telemetry_nerd.model.series import BUCKET_SCHEMA


def buckets(avg, count=None, spread=0.0):
    n = len(avg)
    lo = [None if v is None else v - spread for v in avg]
    hi = [None if v is None else v + spread for v in avg]
    return pl.DataFrame(
        {
            "ts_ms": list(range(n)),
            "series_id": ["s"] * n,
            "avg": avg,
            "min": lo,
            "max": hi,
            "count": count or [4] * n,
        },
        schema=BUCKET_SCHEMA,
    )


P8 = buckets([0.4, 1.3, 34.0, 0.9, None], count=[300, 250, 13, 400, None])


def test_label_reason_and_band_shape():
    with pytest.raises(ValidationError):
        YView(mode="data", label="  ")
    with pytest.raises(ValidationError):
        YView(mode="band", label="b", lo=2, hi=1)
    with pytest.raises(ValidationError):
        YView(mode="data", label="d", lo=1, hi=2)  # lo/hi only for band
    with pytest.raises(ValidationError, match="reason"):
        YView(mode="meaningful", label="m", author="claude")
    with pytest.raises(ValidationError, match="one line"):
        YView(mode="meaningful", label="m", reason="a\nb", author="claude")


def test_spec_round_trips_views():
    spec = ChartSpec.model_validate({"layers": [{"mark": "line+envelope", "data": "d1"}]})
    assert spec.y.views == [] and spec.y.selected is None
