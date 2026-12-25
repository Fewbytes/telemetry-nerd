# tests/unit/test_chart_spec.py
import pytest
from pydantic import ValidationError

from telemetry_nerd.charts.spec import ChartSpec, Layer


def test_spec_requires_a_layer():
    with pytest.raises(ValidationError):
        ChartSpec(layers=[])


def test_unknown_mark_rejected():
    with pytest.raises(ValidationError):
        Layer(mark="pie", data="d1")


def _bar_spec(**bar) -> ChartSpec:
    return ChartSpec(layers=[Layer(mark="bar", data="d1", bar=bar)])


def test_bar_order_given_is_accepted_and_other_orders_are_not():
    assert _bar_spec(order="given").layers[0].bar.order == "given"
    with pytest.raises(ValidationError):
        _bar_spec(order="ascending")
