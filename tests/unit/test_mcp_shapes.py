"""Tool argument shapes Claude tried in live evals (e0k): read when they mean one thing, refused
with a valid example otherwise. Replays every call the 2026-10-03 runs lost to shape."""

import json
from pathlib import Path

from tests.unit.test_mcp import call, text_of

FIXTURE = Path(__file__).parents[1] / "fixtures" / "evals" / "refused_calls.live-sonnet.json"
CALLS = json.loads(FIXTURE.read_text())["calls"]
LL_METHOD = "check_littles_law R = L/(lambda W), 2m windows"

# the runs' workspaces: payment p1 draws d9, p2 draws d7; overload's check_littles_law emitted
# littles_law_ratio on d5
PANELS = {"d9": ["p1"], "d7": ["p2"], "d3": ["p3", "p4"]}
METHODS = {("d5", "littles_law_ratio"): {LL_METHOD}}


def finding_args(c: dict) -> dict:
    return c["args"]


# --- through the MCP server ------------------------------------------------------------------


async def test_mcp_query_accepts_question(wire):
    mcp = wire.target
    c = next(c for c in CALLS if c["id"] == "pf-query-question")
    args = {**c["args"], "start": "now-2h", "end": "now-1h"}
    r = await call(mcp, "query", args)
    assert not r.is_error, text_of(r)
    out = json.loads(text_of(r))
    assert out["question"] == "Which services returned HTTP 5xx and when?"
    assert out["next"] == (
        'show(dataset="d1", question="Which services returned HTTP 5xx and when?")'
    )
