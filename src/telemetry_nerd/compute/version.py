"""What a compute install is (spec 2.5): the fields of `hello`, without importing numpy or polars.

`telemetry-nerd-compute --version --json` prints `info(heavy=False)` in ~50 ms; the worker sends
`info(heavy=True)` as its `hello`, after its imports, with the library versions it loaded."""

from __future__ import annotations

import importlib.util
import os
import platform
from importlib.metadata import PackageNotFoundError, version

from telemetry_nerd.compute import protocol

#: the Python distribution that holds the compute package until P7 renames it (spec 7.2, 1)
DISTRIBUTION = "telemetry-nerd"


def package_version() -> str:
    try:
        return version(DISTRIBUTION)
    except PackageNotFoundError:
        return "0.0.0-dev"


def _dist_version(name: str) -> str | None:
    try:
        return version(name)
    except PackageNotFoundError:
        return None


def is_release(v: str) -> bool:
    """A release build pins the exact compute version; a -dev build matches on the schema."""
    return "dev" not in v


def tier2_available() -> bool:
    """The exec-loop kernel (`telemetry-nerd-compute kernel`) is part of this package."""
    return importlib.util.find_spec("telemetry_nerd.kernels.loop") is not None


def info(*, heavy: bool) -> protocol.Hello:
    h = protocol.Hello(
        protocol=protocol.PROTOCOL,
        package=protocol.PACKAGE,
        version=package_version(),
        commit=os.environ.get("TN_COMMIT") or None,
        schema=protocol.schema_hash(),
        methods=sorted(protocol.METHODS),
        python=platform.python_version(),
        tier2=tier2_available(),
        pid=os.getpid(),
    )
    if heavy:
        import numpy
        import polars

        h.numpy, h.polars = numpy.__version__, polars.__version__
    else:
        h.numpy, h.polars = _dist_version("numpy"), _dist_version("polars")
    return h


def mismatch(theirs: protocol.Hello, ours_version: str | None = None) -> str | None:
    """Why the daemon must not use a worker that said `theirs` (spec 2.5), or None."""
    ours = ours_version or package_version()
    if theirs.protocol != protocol.PROTOCOL:
        return f"protocol {theirs.protocol}, this daemon speaks {protocol.PROTOCOL}"
    if is_release(ours):
        if theirs.version != ours:
            return f"compute {theirs.version}, this daemon is {ours}"
    elif theirs.schema != protocol.schema_hash():
        return (
            f"compute {theirs.version} has protocol schema {theirs.schema[:19]}..., this daemon "
            f"({ours}) has {protocol.schema_hash()[:19]}..."
        )
    return None
