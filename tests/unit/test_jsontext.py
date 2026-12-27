"""jsontext.ascii_compact writes the bytes the Rust daemon hashes (tn-model pyjson: Python's
json.dumps(v, separators=(",", ":")) with ensure_ascii). The expected texts were taken from
CPython's json module once; series ids depend on them, so a change here changes stored ids."""

import pytest

from telemetry_nerd.model import jsontext
from telemetry_nerd.model.series import series_id


@pytest.mark.parametrize(
    ("value", "text"),
    [
        ({"job": "api", "le": "0.5"}, '{"job":"api","le":"0.5"}'),
        ({"name": "café \u2028 東京"}, '{"name":"caf\\u00e9 \\u2028 \\u6771\\u4eac"}'),
        ({"emoji": "\U0001f600"}, '{"emoji":"\\ud83d\\ude00"}'),
        ({"ctl": 'a\nb\t"q"\\ \x01 \x7f'}, '{"ctl":"a\\nb\\t\\"q\\"\\\\ \\u0001 \\u007f"}'),
        (["x", 1, True, None], '["x",1,true,null]'),
    ],
)
def test_ascii_compact_matches_the_hashed_bytes(value, text):
    assert jsontext.ascii_compact(value) == text


def test_series_ids_match_the_rust_daemon():
    # rust/tn-app/src/plot.rs series_ids_match_python
    assert series_id("inline", {"series": "q"}) == "9e35f451bb441835"
    assert series_id("inline", {"series": "cats"}) == "f0a683e4f1d02d37"


def test_key_is_order_independent():
    assert jsontext.key({"b": 1, "a": "x"}) == jsontext.key({"a": "x", "b": 1})


def test_check_finite_refuses_nan_anywhere():
    jsontext.check_finite({"a": [1.0, {"b": 2}]})
    with pytest.raises(ValueError, match=r"x\.a\[1\]"):
        jsontext.check_finite({"a": [1.0, float("nan")]}, "x")
