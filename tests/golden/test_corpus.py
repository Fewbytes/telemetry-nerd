"""The golden corpus as tests (69ix.22): one test per recorded step, against TN_TEST_DAEMON
(default: this checkout's Python daemon as a process). Opt-in (`-m golden`, deselected by
default like calibration): `uv run pytest tests/golden -m golden`, or `scripts/golden.py check`.
"""

from __future__ import annotations

import json

import pytest

from tests.blackbox import golden, harness
from tests.golden.script import SESSIONS

pytestmark = [pytest.mark.golden, pytest.mark.blackbox, pytest.mark.slow]


def _cases() -> list[tuple[str, str]]:
    index = json.loads((golden.CORPUS / "index.json").read_text())
    return [(name, sid) for name, s in index["sessions"].items() for sid in s["steps"]]


@pytest.fixture(scope="module")
def replay() -> dict[str, golden.Session]:
    return golden.run_all(SESSIONS, harness.daemon_spec() or "python")


@pytest.fixture(scope="module")
def tolerances() -> list[golden.Tolerance]:
    return golden.load_tolerances()


@pytest.mark.parametrize(("session", "step"), _cases(), ids=lambda v: v)
def test_step_matches_corpus(replay, tolerances, session, step):
    want = {w.id: w for w in golden.load_steps(session)}[step]
    got = {g.id: g for g in replay[session].steps}.get(step)
    assert got is not None, f"{session}/{step} was not run"
    diffs = golden.compare_steps(session, [want], [got], tolerances)
    assert not diffs, "\n".join(diffs[:50])


def test_no_unrecorded_steps(replay):
    index = json.loads((golden.CORPUS / "index.json").read_text())
    extra = {
        name: sorted({s.id for s in replay[name].steps} - set(index["sessions"][name]["steps"]))
        for name in replay
    }
    assert not any(extra.values()), f"steps not in the corpus (re-record?): {extra}"


def test_tools_list_matches_snapshot(replay):
    main = replay["main"]
    want = json.loads((golden.CORPUS / "tools_list.json").read_text())
    diffs = golden.diff(
        "tools_list",
        want,
        golden.normalize(main.raw["tools_list"], main.ctx),
        golden.load_tolerances(),
    )
    assert not diffs, "\n".join(diffs[:50])
