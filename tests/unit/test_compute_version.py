"""The worker's hello names its distribution and version: a release daemon refuses a compute
whose version is not its own (rust/tn-compute protocol::mismatch), so a wrong distribution name
(it falls back to 0.0.0-dev) would break every release install."""

from __future__ import annotations

import tomllib
from pathlib import Path

from telemetry_nerd.compute import version

ROOT = Path(__file__).resolve().parents[2]


def test_hello_reports_this_distribution_and_its_version():
    project = tomllib.loads((ROOT / "pyproject.toml").read_text())["project"]
    hello = version.info(heavy=False)
    assert (hello.package, hello.version) == (project["name"], project["version"])
