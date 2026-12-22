"""Catalog bounds notation: presets plus any numeric range (bead gd7k)."""

import pytest

from telemetry_nerd.catalog.models import validate_value
from telemetry_nerd.charts.ycontext import natural_range, parse_bounds


@pytest.mark.parametrize(
    ("text", "stored", "rng"),
    [
        ("≥0", "≥0", (0.0, None)),
        ("[0,1]", "[0,1]", (0.0, 1.0)),
        ("none", "none", (None, None)),
        ("[100,599]", "[100,599]", (100.0, 599.0)),
        (" [ 100 , 599 ] ", "[100,599]", (100.0, 599.0)),
        ("[0, 100]", "[0,100]", (0.0, 100.0)),
        ("≥-273.15", "≥-273.15", (-273.15, None)),
        (">=1", "≥1", (1.0, None)),
        ("<=65535", "≤65535", (None, 65535.0)),
        ("[-1,1]", "[-1,1]", (-1.0, 1.0)),
    ],
)
def test_bounds_accept_presets_and_numeric_ranges_in_one_spelling(text, stored, rng):
    assert validate_value("bounds", text) == stored
    assert natural_range(stored) == rng


@pytest.mark.parametrize("bad", ["[5,1]", "[1,1]", "[a,b]", "0..100", "", "[0,inf]", 5, None])
def test_bounds_refuse_what_is_not_a_numeric_range(bad):
    with pytest.raises(ValueError, match="invalid bounds"):
        validate_value("bounds", bad)
    assert parse_bounds(bad) is None


def test_unknown_notation_reads_as_unbounded():
    assert natural_range("nonsense") == (None, None)
    assert natural_range(None) == (None, None)
