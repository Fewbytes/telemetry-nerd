"""The compute wire protocol (spec 2): the committed schema, the codec, the probe, and the input
cache (spec 3.4)."""

from __future__ import annotations

import math
import subprocess
import sys

import msgspec
import numpy as np
import pytest

from telemetry_nerd.compute import protocol as P


def test_the_committed_schema_is_the_protocol():
    assert P.SCHEMA_FILE.read_bytes() == P.render_schema(), (
        "compute.schema.json is stale: regenerate it with "
        "`uv run python -c 'from telemetry_nerd.compute import protocol as P; "
        "P.SCHEMA_FILE.write_bytes(P.render_schema())'`"
    )
    doc = msgspec.json.decode(P.SCHEMA_FILE.read_bytes())
    assert sorted(doc["methods"]) == sorted(P.METHODS) and len(P.METHODS) == 14
    assert P.schema_hash().startswith("sha256:")


def test_the_codec_writes_nan_as_null_numpy_as_numbers_tuples_as_lists():
    out = msgspec.json.decode(P.encode({
        "a": math.nan, "b": np.float64(1.5), "c": np.int64(3), "d": (1, 2),
        "e": np.array([1.0, math.nan]), "f": {3}, "g": np.bool_(True),
    }))  # fmt: skip
    assert out == {"a": None, "b": 1.5, "c": 3, "d": [1, 2], "e": [1.0, None], "f": [3], "g": True}


def test_envelopes_and_strict_args():
    msg = P.decode_message(P.request(7, "spectrum.summary", {"args": {"dataset": "d1"}}))
    assert msg.id == 7 and msg.method == "spectrum.summary"
    params = P.decode_as(msg.params, P.Params)
    args = P.decode_as(msgspec.json.encode(params.args), P.METHODS["spectrum.summary"])
    assert args.dataset == "d1"
    with pytest.raises(msgspec.ValidationError):
        P.decode_as(b'{"dataset": "d1", "nope": 1}', P.METHODS["spectrum.summary"])
    note = P.decode_message(P.notification("$/cancelRequest", {"id": 7}))
    assert note.id is None and P.decode_any(note.params) == {"id": 7}


def test_version_probe_is_cheap_and_names_the_install():
    out = subprocess.run(
        [sys.executable, "-m", "telemetry_nerd.compute", "--version", "--json"],
        capture_output=True, check=True, timeout=60,
    )  # fmt: skip
    hello = P.decode_as(out.stdout.strip(), P.Hello)
    assert hello.protocol == P.PROTOCOL and hello.schema == P.schema_hash()
    assert sorted(hello.methods) == sorted(P.METHODS)
    # the probe imports neither numpy nor polars (spec 2.5: ~50 ms)
    code = (
        "import sys, runpy; sys.argv=['x','--version','--json'];"
        "from telemetry_nerd.compute.__main__ import main; main();"
        "assert 'numpy' not in sys.modules and 'polars' not in sys.modules, sorted(sys.modules)"
    )
    subprocess.run([sys.executable, "-c", code], check=True, capture_output=True, timeout=60)
