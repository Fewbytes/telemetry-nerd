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
from telemetry_nerd.compute.inputs import InputCache
from tests.unit.fakes import make_service
from tests.unit.test_analyze_service import put, step_series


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


def test_input_cache_exports_once_trims_lru_and_forgets(tmp_path):
    svc = make_service(tmp_path)
    ids = [put(svc, step_series(seed=s)) for s in range(3)]
    cache = InputCache(tmp_path / "compute", svc.datasets, max_bytes=10**9)
    first = cache.ensure(ids[0])
    assert cache.ensure(ids[0]) == first and cache.exports == 1
    assert (first / f"{ids[0]}.meta.json").is_file() and (first / f"{ids[0]}.arrow").is_file()
    one = cache.total_bytes()
    cache.max_bytes = int(one * 2.5)  # room for two
    cache.ensure(ids[1])
    cache.ensure(ids[0])  # ids[0] is now the most recent
    cache.ensure(ids[2])
    assert cache.path(ids[0]).is_dir() and cache.path(ids[2]).is_dir()
    assert not cache.path(ids[1]).exists()  # the least recently used went
    cache.forget([ids[0]])
    assert not cache.path(ids[0]).exists()
    # a restart on the same store keeps the exports; a new store never sees them
    again = InputCache(tmp_path / "compute", svc.datasets, max_bytes=10**9)
    assert again.ensure(ids[2]) == cache.path(ids[2]) and again.exports == 0
    other = make_service(tmp_path)
    put(other, step_series())
    fresh = InputCache(tmp_path / "compute", other.datasets)
    assert fresh.inputs != cache.inputs and not cache.inputs.exists()


def test_a_request_dir_is_gone_after_the_call(tmp_path):
    svc = make_service(tmp_path)
    cache = InputCache(tmp_path / "compute", svc.datasets)
    req = cache.request_dir()
    assert (req / "out").is_dir()
    cache.done(req)
    assert not req.exists()
    # a daemon that crashed left one: the next start wipes it
    left = cache.request_dir()
    InputCache(tmp_path / "compute", svc.datasets)
    assert not left.exists()
