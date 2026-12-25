"""What a compute install is (spec 2.5): the fields of `hello`, without importing numpy or polars.

`telemetry-nerd-compute --version --json` prints `info(heavy=False)` in ~50 ms; the worker sends
`info(heavy=True)` as its `hello`, after its imports, with the library versions it loaded."""

from __future__ import annotations

import importlib.util
import os
import platform
from importlib.metadata import PackageNotFoundError, version

from telemetry_nerd.compute import protocol

#: the Python distribution that holds the compute package (spec 7.2, 1; renamed in 69ix.27.4)
DISTRIBUTION = "telemetry-nerd-compute"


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
