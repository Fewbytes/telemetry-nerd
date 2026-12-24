"""A test-only stand-in for the compute pool: the same handlers, the same request and answer
encoding, in this process. For the few tests that monkeypatch model internals (a spy on
`resample.rebucket`, a forced bucket-state flag): a patch cannot reach a worker process. The
service around the call (exports, lookups, outputs, statistics) is still the real one.

    loopback(svc)   # svc's compute calls run here from now on"""

from __future__ import annotations

import msgspec

from telemetry_nerd.compute import protocol as P
from telemetry_nerd.compute.handlers import handle
from telemetry_nerd.compute.pool import _raise_error
from telemetry_nerd.compute.server import _error


class LoopbackPool:
    def __init__(self) -> None:
        self.calls: list[str] = []

    def call(self, method, params, *, deadline_s=None, cancel=None, feature=None) -> P.Result:
        self.calls.append(method)
        wire = P.encode({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
        msg = P.decode_message(wire)
        try:
            result = handle(method, P.decode_as(msg.params, P.Params))
        except Exception as e:  # noqa: BLE001 - mapped as the worker maps it
            raise _raise_error(msgspec.json.decode(P.encode(_error(method, e)), type=P.Error))
        return P.decode_as(P.encode(result), P.Result)

    def prewarm(self) -> None:
        pass


def loopback(svc):
    """Also turns the answer memo off: a test that patches a model wants it to run again."""
    svc.remote.pool = svc.compute_pool = LoopbackPool()
    svc.remote.memo.off()
    return svc
