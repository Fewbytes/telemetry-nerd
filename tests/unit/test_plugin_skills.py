"""The evidence, triage and charting skills (d77.2): the worked triage example runs end to end
through the MCP path on a seeded scenario (slow), and every tool, argument, mark and y-view the
prose names exists.

Calls are `json` blocks right below `<!-- call: scenario=<name> id=<id> [expect=error] -->`; they
run in order per scenario on a fresh service. A string argument `"$<id>.<path>"` is replaced by
that value of an earlier call's result (path parts are keys or list indices)."""

from __future__ import annotations

import json
import re
from collections import defaultdict
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
SKILLS = {name: ROOT / "skills" / name for name in ("evidence", "triage", "charting")}
CALL = re.compile(r"<!--\s*call:\s*(?P<attrs>[^>]*?)\s*-->\s*```json\n(?P<body>.*?)```", re.DOTALL)
SIG = re.compile(r"`(\w+)\(([^`]*)\)`")
REF = re.compile(r"^\$(\w+)((?:\.[\w]+)*)$")
# words in `name(...)` form that are PromQL functions or the tn API, not tools
NOT_TOOLS = {"rate", "sum", "increase", "histogram_quantile", "histogram_count", "histogram_sum",
             "avg_over_time", "max", "avg", "dataset", "put"}  # fmt: skip


def md_files(skill: str | None = None) -> list[Path]:
    roots = [SKILLS[skill]] if skill else list(SKILLS.values())
    return sorted(p for r in roots for p in r.rglob("*.md"))


def calls() -> dict[str, list[dict]]:
    out: dict[str, list[dict]] = defaultdict(list)
    for path in md_files():
        for m in CALL.finditer(path.read_text()):
            attrs = dict(a.split("=", 1) for a in m["attrs"].split())
            call = json.loads(m["body"])
            out[attrs["scenario"]].append(
                {**call, "id": attrs["id"], "expect": attrs.get("expect", "ok")}
            )
    return out


CALLS = calls()


def resolve(value: Any, results: dict[str, Any]) -> Any:
    """Replace `$id.path` strings by the value at that path of an earlier result."""
    if isinstance(value, dict):
        return {k: resolve(v, results) for k, v in value.items()}
    if isinstance(value, list):
        return [resolve(v, results) for v in value]
    if isinstance(value, str) and (m := REF.match(value)):
        node = results[m[1]]
        for part in m[2].split(".")[1:]:
            node = node[int(part)] if isinstance(node, list) else node[part]
        return node
    return value


# --- the worked triage example runs ---------------------------------------------------------------


def test_examples_have_the_flow():
    assert set(CALLS) == {"triage", "payment"}
    tools = [c["tool"] for c in CALLS["payment"]]
    # services before the blast radius; a cause hypothesis only once the episode is found
    assert tools.index("entities") < tools.index("query")
    assert tools.index("binding_suggest") < tools.index("query")
    assert tools.index("annotate") < tools.index("hypothesis_create")
    assert tools.count("hypothesis_create") >= 2
    assert tools[-2:] == ["hypothesis_update", "hypothesis_update"]
    tools = [c["tool"] for c in CALLS["triage"]]
    for t in ("binding_suggest", "binding_accept", "show_binding", "binding_verdict",
              "query_distribution", "compare_seasonal", "hypothesis_create", "finding_create",
              "hypothesis_update", "annotate"):  # fmt: skip
        assert t in tools, t
    assert tools.index("binding_verdict") < tools.index("finding_create")
    assert len({c["id"] for c in CALLS["triage"]}) == len(CALLS["triage"])


# --- the prose names real tools, arguments, marks and y-views ------------------------------------
def parts(args: str) -> list[str]:
    """Top-level comma / pipe separated pieces of a signature like `a, b=[x, y] | c`."""
    out, depth, cur = [], 0, ""
    for ch in args:
        depth += ch in "[{(<"
        depth -= ch in "]})>"
        if ch in ",|" and depth == 0:
            out.append(cur)
            cur = ""
        else:
            cur += ch
    return out + [cur]


DEBUGGING_SKILL = ROOT / "plugins/debugging/skills/debugging/SKILL.md"
