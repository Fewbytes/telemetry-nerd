"""Kernel-side per-run state. The kernel (`kernels.loop`) calls `begin_run(env, cwd)` before
each run.

Kernels are persistent, so per-run settings (e.g. `TN_RUN_DIR`) cannot be fixed at process
start: `begin_run` sets this run's environment, removes the previous run's keys that are not
set again, resets the working directory and calls the registered `on_run` hooks. Libraries
that cache per-run state (the `tn` client) either read `os.environ` lazily or register a hook:

    from telemetry_nerd.kernels.runtime import on_run

    @on_run
    def _reset() -> None: ...

Each run also finds `tn`, `pl` (polars) and `np` (numpy) bound (`provide`), so code that
forgets `import telemetry_nerd.tn as tn` still runs.

Stdlib only at import: it is imported inside the kernel.
"""

from __future__ import annotations

import importlib
import os
from collections.abc import Callable

_hooks: list[Callable[[], None]] = []
_applied: set[str] = set()
_home = os.getcwd()


def on_run(fn: Callable[[], None]) -> Callable[[], None]:
    """Register `fn` to run at the start of every run (after env and cwd are set)."""
    if fn not in _hooks:
        _hooks.append(fn)
    return fn


def begin_run(env: dict[str, str] | None, cwd: str | None) -> None:
    """Apply a run's settings: its environment (the previous run's keys that are not set again
    are removed) and working directory (None: the kernel's home)."""
    global _applied
    env = dict(env or {})
    for key in _applied - env.keys():
        os.environ.pop(key, None)
    os.environ.update(env)
    _applied = set(env)
    os.chdir(cwd or _home)
    for hook in _hooks:
        hook()


#: names every run finds bound in the kernel (unless the code rebound them): run_code without
#: `import telemetry_nerd.tn as tn` failed with NameError in a live eval (1w7)
PROVIDED = {"tn": "telemetry_nerd.tn", "pl": "polars", "np": "numpy"}


def provide(ns: dict) -> None:
    """Bind `PROVIDED` names in the user namespace `ns` where they are not bound yet; a module
    that cannot be imported is left out (the code's own import then says why)."""
    for name, module in PROVIDED.items():
        if name in ns:
            continue
        try:
            ns[name] = importlib.import_module(module)
        except ImportError:
            pass
