"""The model-selection skill (telemetry-nerd-5iay.1): it cites only registered tools, maps a
symptom to each of RED, USE and Little's law, and covers the case where none fits."""

from __future__ import annotations

import re
from pathlib import Path

from mcp import Client

from telemetry_nerd.mcp.server import build_mcp
from tests.unit.fakes import make_service

SKILL = Path(__file__).resolve().parents[2] / "skills" / "model-selection" / "SKILL.md"
CITED_TOOLS = {
    "binding_suggest", "binding_accept", "binding_verdict", "check_littles_law", "analyze",
    "compare_seasonal", "fleet", "gap_create", "hypothesis_create",
}  # fmt: skip


async def test_model_selection_skill_cites_registered_tools_and_maps_each_model(tmp_path):
    async with Client(build_mcp(make_service(tmp_path), "http://x")) as c:
        registered = {t.name for t in (await c.list_tools()).tools}
    named = {w for w in re.findall(r"`([a-z_]+)`", SKILL.read_text()) if w in registered}
    assert named == CITED_TOOLS, named ^ CITED_TOOLS
    # snake_case names in backticks that are not registered tools are typos or stale names
    snake = {w for w in re.findall(r"`([a-z]+_[a-z_]+)`", SKILL.read_text())}
    unregistered = snake - registered - {"at_capacity", "join_on", "L_high", "L_low", "littles_law"}
    assert not unregistered, unregistered
    # it maps a symptom to each model and covers the case where none fits
    body = SKILL.read_text()
    head = body.split("---")[1]
    assert "name: model-selection" in head and "description: This skill should be used when" in head
    for section in ("## Symptom to model", "## What a verdict licenses", "## When none fits"):
        assert section in body, section
    for model in ("`RED`", "`USE`", "Little's law"):
        assert model in body, model
