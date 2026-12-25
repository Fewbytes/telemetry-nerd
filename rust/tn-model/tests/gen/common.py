# ruff: noqa: BLE001 -- a generator records any exception as the case outcome
import math
import pathlib
import sys

import orjson

sys.path.insert(0, str(pathlib.Path(__file__).parent))
FIX = pathlib.Path(__file__).resolve().parents[1] / "fixtures"


def enc(x):
    """JSON-safe: floats non-finite as strings, tuples/sets as lists, dataclasses as dicts."""
    import dataclasses

    if isinstance(x, float):
        if math.isnan(x):
            return "NaN"
        if math.isinf(x):
            return "Infinity" if x > 0 else "-Infinity"
        return x
    if isinstance(x, (list, tuple)):
        return [enc(v) for v in x]
    if isinstance(x, (set, frozenset)):
        return sorted(enc(v) for v in x)
    if isinstance(x, dict):
        return {str(k): enc(v) for k, v in x.items()}
    if dataclasses.is_dataclass(x):
        return {
            f.name: enc(getattr(x, f.name))
            for f in dataclasses.fields(x)
            if not f.name.startswith("_")
        }
    return x


def run(f, *a, **k):
    try:
        return {"ok": enc(f(*a, **k))}
    except Exception as e:
        return {"err": f"{type(e).__name__}: {e}"}


def write(name, data):
    b = orjson.dumps(data)
    (FIX / f"{name}.json").write_bytes(b)
    print(name, len(b), "bytes")
