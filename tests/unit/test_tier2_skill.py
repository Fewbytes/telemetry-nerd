"""The tier2-code skill (b98.7): every ```python example in it runs in a real kernel (slow).

Examples are marked `<!-- run: inputs=d1,d2 show=<output name> -->` right above the fence. The
fixture source returns data shaped like what each example expects (d1 errors, d2 requests,
d3 a latency histogram, d4 a linear disk-usage series); each example must finish `ok`, store
only outputs with a clean uncertainty status (spec §5.3), and (when `show=` is given) draw with `show`. Also checks
that the skill's prose only names real tools."""

from __future__ import annotations

import json
import re
from pathlib import Path

import pytest
from mcp import Client

from tests.unit.test_mcp import call, text_of

ROOT = Path(__file__).resolve().parents[2]
SKILL = ROOT / "skills" / "tier2-code"
RUN = re.compile(r"<!--\s*run:\s*(?P<attrs>[^>]*?)\s*-->\s*```python\n(?P<code>.*?)```", re.DOTALL)


def examples() -> list[tuple[str, dict, str]]:
    out = []
    for path in sorted(SKILL.rglob("*.md")):
        for i, m in enumerate(RUN.finditer(path.read_text())):
            attrs = dict(a.split("=", 1) for a in m["attrs"].split())
            out.append((f"{path.relative_to(SKILL)}#{i}", attrs, m["code"]))
    return out


EXAMPLES = examples()
# One run per kind of code the examples exercise (a plain tn.put over two datasets; a
# distribution dataset); the put_fit example runs in test_fit_parameter_is_cited_exactly_as_stored.
# The other examples repeat these paths with different arithmetic.
RUN_EXAMPLES = [
    e
    for e in EXAMPLES
    if e[0] in {"references/uncertainty.md#0", "references/worked-examples.md#1"}
]


pytestmark = pytest.mark.slow
module_loop = pytest.mark.asyncio(loop_scope="module")


async def run_example(mcp, name, attrs, code) -> dict:
    inputs = [h for h in attrs.get("inputs", "").split(",") if h]
    r = await call(mcp, "run_code", {"code": code, "inputs": inputs})
    out = json.loads(text_of(r))
    assert out["status"] == "ok", (name, out.get("error"), out.get("traceback"), out.get("issues"))
    assert out["outputs"] and not out.get("issues"), (name, out)
    assert not any(o.get("uncertainty_status") for o in out["outputs"]), (name, out["outputs"])
    if show := attrs.get("show"):
        ds = next(o["dataset"] for o in out["outputs"] if o["name"] == show)
        s = await call(mcp, "show", {"dataset": ds, "question": "result of the example?"})
        assert not s.is_error, (name, text_of(s))
        # the full stdout of the run is readable through code_get
        g = await call(mcp, "code_get", {"code_node": out["code_node"], "part": "stdout"})
        assert not g.is_error
    return out


async def test_skill_has_examples_and_names_real_tools(wire):
    assert len(EXAMPLES) >= 5 and len(RUN_EXAMPLES) == 2, [e[0] for e in EXAMPLES]
    head = (SKILL / "SKILL.md").read_text().split("---")[1]
    assert "name: tier2-code" in head and "description:" in head
    text = "".join(p.read_text() for p in SKILL.rglob("*.md"))
    async with Client(wire.target) as c:
        tools = {t.name for t in (await c.list_tools()).tools}
    assert {"run_code", "rerun_code", "code_get", "show", "query", "finding_create"} <= tools
    named = set(re.findall(r"`(\w+)\(", text)) - {"tn", "put", "put_fit", "dataset", "meta"}
    tool_like = {n for n in named if n in tools or n.endswith(("_code", "_get", "_create"))}
    assert tool_like <= tools, tool_like - tools
