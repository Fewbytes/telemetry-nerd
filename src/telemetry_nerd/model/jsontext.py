"""JSON text through orjson (the project never uses the stdlib json module).

`ascii_compact` reproduces, byte for byte, the text the daemon hashes and stores: what Python's
`json.dumps(v, separators=(",", ":"))` wrote (`ensure_ascii`: every character outside printable
ASCII as a lowercase `\\uXXXX` escape, astral ones as a surrogate pair). The Rust daemon
(`tn-model/src/pyjson.rs`) writes the same bytes, so series ids and stored label text agree on both
sides. Its values are JSON strings, integers, booleans, null and containers of them: floats would
not reproduce Python's `repr`.
"""

from __future__ import annotations

import math
import re
from typing import Any

import orjson

_NON_ASCII = re.compile(r"[^\x00-\x7e]")


def _escape(m: re.Match[str]) -> str:
    c = ord(m.group())
    if c < 0x10000:
        return f"\\u{c:04x}"
    c -= 0x10000
    return f"\\u{0xD800 | (c >> 10):04x}\\u{0xDC00 | (c & 0x3FF):04x}"


def ascii_compact(v: Any) -> str:
    """`v` as compact, ASCII-only JSON text (key order as given)."""
    # orjson escapes the control characters itself; DEL and non-ASCII are left raw for us
    return _NON_ASCII.sub(_escape, orjson.dumps(v).decode())


def key(v: Any) -> str:
    """A canonical text key for `v` (sorted keys), for comparisons within one process."""
    return orjson.dumps(v, option=orjson.OPT_SORT_KEYS, default=str).decode()


def check_finite(v: Any, what: str = "value") -> None:
    """Raise ValueError if `v` holds a non-finite float (orjson would write it as null)."""
    if isinstance(v, float):
        if not math.isfinite(v):
            raise ValueError(f"{what}: {v!r} is not a finite number")
    elif isinstance(v, dict):
        for k, x in v.items():
            check_finite(x, f"{what}.{k}")
    elif isinstance(v, list | tuple):
        for i, x in enumerate(v):
            check_finite(x, f"{what}[{i}]")
