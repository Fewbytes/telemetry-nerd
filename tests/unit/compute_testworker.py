"""A compute worker with three extra test methods, run as `python compute_testworker.py serve`:

- `test.sleep {seconds}`: sleeps in Python (cancellable: the cancel signal lands between
  bytecodes), then answers its pid
- `test.crash`: the process exits at once (as a segfault or the OOM killer would end it)
- `test.pid`: answers its pid
- `test.modules`: the modules it imported and the files it holds open

`TN_TEST_HELLO_VERSION` / `TN_TEST_HELLO_SCHEMA` / `TN_TEST_HELLO_PROTOCOL` replace that field of
its hello, for the version-mismatch tests."""

from __future__ import annotations

import os
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "src"))

import msgspec

from telemetry_nerd.compute import handlers, version
from telemetry_nerd.compute import protocol as P
from telemetry_nerd.compute.__main__ import main


class SleepArgs(msgspec.Struct):
    seconds: float = 0.0


class NoArgs(msgspec.Struct):
    pass


def _sleep(ctx, a: SleepArgs) -> handlers.Reply:
    end = time.monotonic() + a.seconds
    while time.monotonic() < end:
        time.sleep(0.01)
    return handlers.Reply({"pid": os.getpid()})


def _crash(ctx, a) -> handlers.Reply:
    os._exit(9)


def _pid(ctx, a) -> handlers.Reply:
    return handlers.Reply({"pid": os.getpid()})


def _modules(ctx, a) -> handlers.Reply:
    """What this worker imported and opened: compute never opens the daemon's databases."""
    fds = []
    for fd in os.listdir("/proc/self/fd") if os.path.isdir("/proc/self/fd") else []:
        try:
            fds.append(os.readlink(f"/proc/self/fd/{fd}"))
        except OSError:
            pass
    return handlers.Reply({"modules": sorted(sys.modules), "files": fds})


P.METHODS.update(
    {"test.sleep": SleepArgs, "test.crash": NoArgs, "test.pid": NoArgs, "test.modules": NoArgs}
)
handlers.HANDLERS.update(
    {"test.sleep": _sleep, "test.crash": _crash, "test.pid": _pid, "test.modules": _modules}
)

_info = version.info


def _patched(*, heavy: bool) -> P.Hello:
    h = _info(heavy=heavy)
    h.version = os.environ.get("TN_TEST_HELLO_VERSION", h.version)
    h.schema = os.environ.get("TN_TEST_HELLO_SCHEMA", h.schema)
    h.protocol = int(os.environ.get("TN_TEST_HELLO_PROTOCOL", h.protocol))
    return h


version.info = _patched

if __name__ == "__main__":
    main()
